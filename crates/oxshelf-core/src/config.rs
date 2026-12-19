//! BookStack environment mapping without changing the process environment.

use sqlx::{
    Connection, MySqlConnection,
    mysql::{MySqlConnectOptions, MySqlSslMode},
};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

use crate::{
    db::{DbKind, DbPool},
    schema::{InvalidPrefix, TablePrefix},
};
#[path = "config_m5.rs"]
mod m5;
pub use m5::*;
#[path = "config_otel.rs"]
mod telemetry;
pub use telemetry::{OtelConfig, OtelSampler};
#[path = "config_embeddings.rs"]
mod embeddings_cfg;
pub use embeddings_cfg::{EmbeddingsConfig, EmbeddingsProviderKind, MAX_EMBEDDING_DIMENSIONS};

/// TLS transport verification mode for MySQL and MariaDB connections.
///
/// Configured via `DB_SSL_MODE` (`disabled`, `preferred`, `required`,
/// `verify_ca`/`verify-ca`, or `verify_identity`/`verify-identity`). Defaults
/// to `VerifyCa` when `DB_SSL_CA` or `MYSQL_ATTR_SSL_CA` is set without an
/// explicit `DB_SSL_MODE`, and to `Preferred` otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbSslMode {
    /// Connect without TLS.
    Disabled,
    /// Negotiate TLS when offered by the server, falling back to plaintext otherwise.
    Preferred,
    /// Require TLS without verifying the server certificate.
    Required,
    /// Require TLS and verify the server certificate against configured CA roots.
    VerifyCa,
    /// Require TLS and verify both the CA chain and server hostname.
    VerifyIdentity,
}

impl DbSslMode {
    fn parse(raw: Option<&str>, has_ca: bool) -> Result<Self, ConfigError> {
        let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(if has_ca { Self::VerifyCa } else { Self::Preferred });
        };
        match value.to_ascii_lowercase().as_str() {
            "disabled" => Ok(Self::Disabled),
            "preferred" => Ok(Self::Preferred),
            "required" => Ok(Self::Required),
            "verify_ca" | "verify-ca" => Ok(Self::VerifyCa),
            "verify_identity" | "verify-identity" => Ok(Self::VerifyIdentity),
            _ => Err(ConfigError::Invalid("DB_SSL_MODE")),
        }
    }

    fn into_sqlx(self) -> MySqlSslMode {
        match self {
            Self::Disabled => MySqlSslMode::Disabled,
            Self::Preferred => MySqlSslMode::Preferred,
            Self::Required => MySqlSslMode::Required,
            Self::VerifyCa => MySqlSslMode::VerifyCa,
            Self::VerifyIdentity => MySqlSslMode::VerifyIdentity,
        }
    }
}

/// Errors in supported BookStack settings. Values are omitted from diagnostics.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The environment file was unreadable or malformed.
    #[error("could not read or parse the environment file")]
    Dotenv,
    /// The named setting has an invalid value.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// The configured driver is unknown.
    #[error("unsupported DB_CONNECTION: expected mysql, mariadb, pgsql, postgres, postgresql, or sqlite")]
    DatabaseDriver,
    /// The database table prefix was invalid.
    #[error(transparent)]
    Prefix(#[from] InvalidPrefix),
}

/// Effective disk chosen by the BookStack storage environment settings.
///
/// ```
/// use oxshelf_core::config::{OxShelfConfig, StorageMode};
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("STORAGE_TYPE", "local_secure")])?;
/// assert_eq!(config.image_storage(), StorageMode::LocalSecure);
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageMode {
    /// Public local image files. Attachments are always private.
    Local,
    /// Local images gated by the application's public access setting.
    LocalSecure,
    /// Local images additionally gated by their owning entity.
    LocalSecureRestricted,
    /// S3-compatible object storage.
    S3,
}

impl StorageMode {
    fn parse(value: &str, key: &'static str) -> Result<Self, ConfigError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" => Ok(Self::Local),
            "local_secure" => Ok(Self::LocalSecure),
            "local_secure_restricted" => Ok(Self::LocalSecureRestricted),
            "s3" => Ok(Self::S3),
            _ => Err(ConfigError::Invalid(key)),
        }
    }
}

/// Paper size for PDF export.
///
/// ```
/// use oxshelf_core::config::{ExportPageSize, OxShelfConfig};
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("EXPORT_PAGE_SIZE", "letter")])?;
/// assert_eq!(config.export_page_size(), ExportPageSize::Letter);
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportPageSize {
    /// ISO A4, the BookStack default.
    #[default]
    A4,
    /// US Letter.
    Letter,
}

/// A PDF converter command parsed for direct execution, not shell evaluation.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("EXPORT_PDF_COMMAND", "pdf {input_html_path} {output_pdf_path}")])?;
/// assert_eq!(config.export_pdf_command().map(|cmd| cmd.executable()), Some("pdf"));
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
pub struct ExportPdfCommand {
    executable: String,
    args: Vec<String>,
}

impl ExportPdfCommand {
    /// Program name or path passed directly to the process API.
    pub fn executable(&self) -> &str {
        &self.executable
    }

    /// Literal arguments, with any path placeholders still intact.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    fn parse(value: Option<&str>) -> Result<Option<Self>, ConfigError> {
        let Some(command) = enabled_setting(value.map(|value| value.trim_matches([' ', '\t']))) else {
            return Ok(None);
        };
        let invalid = ConfigError::Invalid("EXPORT_PDF_COMMAND");
        // Like Sendmail, accept space/tab separation but no quoting or shell syntax.
        // Curly braces remain literal for the renderer's input/output placeholders.
        if command.chars().any(|ch| ch.is_control() && ch != '\t')
            || command.contains([';', '&', '|', '<', '>', '`', '$', '(', ')', '\'', '"', '\\'])
        {
            return Err(invalid);
        }
        let mut words = command.split_ascii_whitespace();
        let executable = words
            .next()
            .filter(|word| !word.starts_with('-'))
            .ok_or(invalid)?;
        Ok(Some(Self {
            executable: executable.to_owned(),
            args: words.map(str::to_owned).collect(),
        }))
    }
}

/// Settings parsed into redacting, zeroizing wrappers (`AppKey`, `SecretString`). They are removed
/// from the raw settings map so [`OxShelfConfig::get`] can't expose them and no unzeroized copy
/// outlives parsing.
pub const M5_SECRET_KEYS: [&str; 15] = [
    "APP_KEY",
    "LDAP_PASS",
    "OIDC_CLIENT_SECRET",
    "SAML2_SP_x509_KEY",
    "SAML2_ONELOGIN_OVERRIDES",
    "GOOGLE_APP_SECRET",
    "GITHUB_APP_SECRET",
    "FACEBOOK_APP_SECRET",
    "SLACK_APP_SECRET",
    "TWITTER_APP_SECRET",
    "AZURE_APP_SECRET",
    "OKTA_APP_SECRET",
    "GITLAB_APP_SECRET",
    "TWITCH_APP_SECRET",
    "DISCORD_APP_SECRET",
];

/// Raw settings map that zeroizes authentication secrets and collector headers when dropped.
struct ScrubSecrets(BTreeMap<String, String>);

impl ScrubSecrets {
    fn take_without_secrets(&mut self) -> BTreeMap<String, String> {
        self.scrub();
        std::mem::take(&mut self.0)
    }

    fn scrub(&mut self) {
        for key in M5_SECRET_KEYS.into_iter().chain([
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
            "EMBEDDINGS_API_KEY",
        ]) {
            if let Some(mut value) = self.0.remove(key) {
                zeroize::Zeroize::zeroize(&mut value);
            }
        }
    }
}

impl Drop for ScrubSecrets {
    fn drop(&mut self) {
        self.scrub();
    }
}

pub(crate) fn enabled_setting(value: Option<&str>) -> Option<&str> {
    value.filter(|word| !matches!(word.to_ascii_lowercase().as_str(), "" | "0" | "false" | "(false)"))
}

pub(crate) fn bool_setting(
    value: Option<&str>,
    key: &'static str,
    default: bool,
) -> Result<bool, ConfigError> {
    match value.map(|value| value.trim().to_ascii_lowercase()).as_deref() {
        None => Ok(default),
        Some("false" | "(false)" | "0") => Ok(false),
        Some("true" | "(true)" | "1") => Ok(true),
        _ => Err(ConfigError::Invalid(key)),
    }
}

const DEFAULT_SESSION_COOKIE_NAME: &str = "oxshelf_session";

/// Parsed OxShelf configuration. Debug output redacts environment settings.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test/kb")])?;
/// assert_eq!(config.mount_path(), "/kb");
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
pub struct OxShelfConfig {
    values: BTreeMap<String, String>,
    allow_robots: Option<bool>,
    avatar_url: Option<String>,
    app_url: Url,
    mount_path: String,
    prefix: TablePrefix,
    db_kind: DbKind,
    db_host: String,
    db_port: u16,
    file_upload_limit_bytes: u64,
    upload_spool_limit_bytes: u64,
    image_storage: StorageMode,
    attachment_storage: StorageMode,
    drawio: Option<Url>,
    iframe_sources: Vec<String>,
    app_timezone: jiff::tz::TimeZone,
    display_timezone: jiff::tz::TimeZone,
    api_default_item_count: u32,
    api_max_item_count: u32,
    api_requests_per_min: u32,
    ip_address_precision: u8,
    allow_internal_ssr: bool,
    export_pdf_command: Option<ExportPdfCommand>,
    export_pdf_command_timeout: Duration,
    allow_untrusted_server_fetching: bool,
    auto_lang_public: bool,
    auth_method: AuthMethod,
    auth_auto_initiate: bool,
    app_key: Option<AppKey>,
    ldap: LdapConfig,
    saml2: Saml2Config,
    oidc: OidcConfig,
    social: SocialConfig,
    mcp: crate::mcp::McpConfig,
    otel: OtelConfig,
    embeddings: EmbeddingsConfig,
    db_ssl_mode: DbSslMode,
    db_ssl_ca: Option<PathBuf>,
}

impl fmt::Debug for OxShelfConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OxShelfConfig")
            .field("mount_path", &self.mount_path)
            .field("prefix", &self.prefix)
            .field("environment", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl OxShelfConfig {
    /// Rechecks the MCP transport policy before serving requests.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
    /// config.validate_server_transport()?;
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn validate_server_transport(&self) -> Result<(), ConfigError> {
        self.mcp
            .validate_https(self.app_url.as_str(), self.get("APP_ENV").unwrap_or("production"))
    }

    /// Parses settings in order. A later entry overrides an earlier one.
    pub fn from_pairs<K, V>(pairs: impl IntoIterator<Item = (K, V)>) -> Result<Self, ConfigError>
    where
        K: Into<String>,
        V: Into<String>,
    {
        // Secrets are zeroized on every exit path, including early config errors.
        let mut scrubbed = ScrubSecrets(pairs.into_iter().map(|(k, v)| (k.into(), v.into())).collect());
        let app_env = scrubbed.0.entry("APP_ENV".into()).or_default();
        if app_env.trim().is_empty() {
            *app_env = "production".into();
        }
        let values = &scrubbed.0;
        let get = |key: &str| values.get(key).map(String::as_str);
        let db_kind = DbKind::from_driver(get("DB_CONNECTION").unwrap_or("mysql"))
            .ok_or(ConfigError::DatabaseDriver)?;
        let allow_robots = get("ALLOW_ROBOTS")
            .map(|value| bool_setting(Some(value), "ALLOW_ROBOTS", false))
            .transpose()?;
        let avatar_fetch = bool_setting(get("AVATAR_FETCH"), "AVATAR_FETCH", true)?;
        let disable_services = bool_setting(
            get("DISABLE_EXTERNAL_SERVICES"),
            "DISABLE_EXTERNAL_SERVICES",
            false,
        )?;
        let avatar_url = if avatar_fetch {
            match get("AVATAR_URL") {
                Some(value) => enabled_setting(Some(value.trim())).map(str::to_owned),
                None if !disable_services => {
                    Some("https://www.gravatar.com/avatar/${hash}?s=${size}&d=identicon".into())
                }
                None => None,
            }
        } else {
            None
        };
        let raw_app_url = get("APP_URL").unwrap_or("http://localhost");
        let trimmed_app_url = raw_app_url.trim();
        if trimmed_app_url
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return Err(ConfigError::Invalid("APP_URL"));
        }
        // Require a canonical `http://` or `https://` delimiter and validate the raw path
        // before `Url::parse` normalizes single-slash schemes, backslashes, or dot segments.
        let after_scheme = trimmed_app_url
            .get(..8)
            .filter(|prefix| prefix.eq_ignore_ascii_case("https://"))
            .map(|_| &trimmed_app_url[8..])
            .or_else(|| {
                trimmed_app_url
                    .get(..7)
                    .filter(|prefix| prefix.eq_ignore_ascii_case("http://"))
                    .map(|_| &trimmed_app_url[7..])
            })
            .ok_or(ConfigError::Invalid("APP_URL"))?;
        if after_scheme.is_empty() || after_scheme.starts_with(['/', '\\']) {
            return Err(ConfigError::Invalid("APP_URL"));
        }
        if let Some(slash) = after_scheme.find(['/', '\\']) {
            let raw_path = &after_scheme[slash..];
            if raw_path.contains(['%', '\\', '?', '#'])
                || raw_path.contains("//")
                || raw_path
                    .trim_end_matches('/')
                    .split('/')
                    .skip(1)
                    .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
            {
                return Err(ConfigError::Invalid("APP_URL mount path"));
            }
        }
        let mut app_url = Url::parse(trimmed_app_url).map_err(|_| ConfigError::Invalid("APP_URL"))?;
        if !matches!(app_url.scheme(), "http" | "https")
            || app_url.host_str().is_none()
            || !app_url.username().is_empty()
            || app_url.password().is_some()
            || app_url.query().is_some()
            || app_url.fragment().is_some()
        {
            return Err(ConfigError::Invalid("APP_URL"));
        }
        let mcp = crate::mcp::McpConfig::parse(get)?;
        mcp.validate_https(app_url.as_str(), get("APP_ENV").unwrap_or("production"))?;
        let raw_path = app_url.path();
        let mount_path = raw_path.trim_end_matches('/').to_owned();
        if !mount_path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
            || raw_path.contains("//")
            || (!mount_path.is_empty()
                && mount_path
                    .split('/')
                    .skip(1)
                    .any(|segment| segment.is_empty() || matches!(segment, "." | "..")))
        {
            return Err(ConfigError::Invalid("APP_URL mount path"));
        }
        app_url.set_path(&format!("{mount_path}/"));
        let prefix = TablePrefix::new(get("DB_TABLE_PREFIX").unwrap_or_default())?;
        let network_setting = |key| if db_kind == DbKind::Sqlite { None } else { get(key) };
        let (db_host, host_port) = database_host(network_setting("DB_HOST").unwrap_or("127.0.0.1"))?;
        let db_host = db_host.to_owned();
        let db_port = host_port
            .or_else(|| network_setting("DB_PORT"))
            .unwrap_or(if db_kind == DbKind::Postgres {
                "5432"
            } else {
                "3306"
            })
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or(ConfigError::Invalid("DB_PORT"))?;
        let db_ssl_ca = match network_setting("DB_SSL_CA")
            .filter(|value| !value.trim().is_empty())
            .map(|value| ("DB_SSL_CA", value))
            .or_else(|| {
                db_kind
                    .mysql_family()
                    .then(|| get("MYSQL_ATTR_SSL_CA"))
                    .flatten()
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| ("MYSQL_ATTR_SSL_CA", value))
            }) {
            Some((key, raw)) => {
                if raw.chars().any(char::is_control) {
                    return Err(ConfigError::Invalid(key));
                }
                Some(PathBuf::from(raw.trim()))
            }
            None => None,
        };
        let db_ssl_mode = DbSslMode::parse(network_setting("DB_SSL_MODE"), db_ssl_ca.is_some())?;
        if db_ssl_mode == DbSslMode::Disabled && db_ssl_ca.is_some() {
            return Err(ConfigError::Invalid("DB_SSL_MODE"));
        }
        let file_upload_limit_bytes = get("FILE_UPLOAD_SIZE_LIMIT")
            .unwrap_or("50")
            .parse::<u64>()
            .ok()
            .filter(|mib| *mib > 0)
            .and_then(|mib| mib.checked_mul(1024 * 1024))
            .ok_or(ConfigError::Invalid("FILE_UPLOAD_SIZE_LIMIT"))?;
        let upload_spool_limit_bytes = get("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB")
            .unwrap_or("256")
            .parse::<u64>()
            .ok()
            .filter(|mib| *mib > 0)
            .and_then(|mib| mib.checked_mul(1024 * 1024))
            .ok_or(ConfigError::Invalid("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB"))?;
        if file_upload_limit_bytes > upload_spool_limit_bytes {
            return Err(ConfigError::Invalid("FILE_UPLOAD_SIZE_LIMIT"));
        }
        let storage = get("STORAGE_TYPE").unwrap_or("local");
        StorageMode::parse(storage, "STORAGE_TYPE")?;
        let image_storage =
            StorageMode::parse(get("STORAGE_IMAGE_TYPE").unwrap_or(storage), "STORAGE_IMAGE_TYPE")?;
        let attachment_storage = StorageMode::parse(
            get("STORAGE_ATTACHMENT_TYPE").unwrap_or(storage),
            "STORAGE_ATTACHMENT_TYPE",
        )?;
        let drawio = drawio_url(get("DRAWIO"), get("DISABLE_EXTERNAL_SERVICES"))?;
        let number = |key, default| {
            get(key).map_or(Ok(default), |value| {
                value.trim().parse::<u32>().map_err(|_| ConfigError::Invalid(key))
            })
        };
        let app_timezone = jiff::tz::TimeZone::get(get("APP_TIMEZONE").unwrap_or("UTC"))
            .map_err(|_| ConfigError::Invalid("APP_TIMEZONE"))?;
        let display_timezone = match get("APP_DISPLAY_TIMEZONE").filter(|value| !value.is_empty()) {
            Some(value) => {
                jiff::tz::TimeZone::get(value).map_err(|_| ConfigError::Invalid("APP_DISPLAY_TIMEZONE"))?
            }
            None => app_timezone.clone(),
        };
        if let Some(name) = get("SESSION_COOKIE_NAME")
            && (name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&byte)))
        {
            return Err(ConfigError::Invalid("SESSION_COOKIE_NAME"));
        }
        let api_default_item_count = number("API_DEFAULT_ITEM_COUNT", 100)?.max(1);
        let api_max_item_count = number("API_MAX_ITEM_COUNT", 500)?.max(1);
        let api_requests_per_min = number("API_REQUESTS_PER_MIN", 180)?;
        let ip_address_precision = get("IP_ADDRESS_PRECISION").map_or(Ok(4), |value| {
            value
                .trim()
                .parse::<i64>()
                .map(|value| value.clamp(0, 4) as u8)
                .map_err(|_| ConfigError::Invalid("IP_ADDRESS_PRECISION"))
        })?;
        let allow_internal_ssr = bool_setting(
            get("OXSHELF_ALLOW_INTERNAL_SSR"),
            "OXSHELF_ALLOW_INTERNAL_SSR",
            false,
        )?;
        let export_pdf_command = ExportPdfCommand::parse(get("EXPORT_PDF_COMMAND"))?;
        let timeout = get("EXPORT_PDF_COMMAND_TIMEOUT")
            .unwrap_or("15")
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|seconds| *seconds > 0)
            .ok_or(ConfigError::Invalid("EXPORT_PDF_COMMAND_TIMEOUT"))?;
        let allow_untrusted_server_fetching = bool_setting(
            get("ALLOW_UNTRUSTED_SERVER_FETCHING"),
            "ALLOW_UNTRUSTED_SERVER_FETCHING",
            false,
        )?;
        let auto_lang_public = bool_setting(get("APP_AUTO_LANG_PUBLIC"), "APP_AUTO_LANG_PUBLIC", true)?;
        if get("ALLOWED_SSR_HOSTS").is_some_and(|value| value.chars().any(char::is_control)) {
            return Err(ConfigError::Invalid("ALLOWED_SSR_HOSTS"));
        }
        let auth_method = AuthMethod::parse(get("AUTH_METHOD"))?;
        let auth_auto_initiate = bool_setting(get("AUTH_AUTO_INITIATE"), "AUTH_AUTO_INITIATE", false)?;
        let app_key = match get("APP_KEY").filter(|value| !value.is_empty()) {
            Some(raw) => Some(AppKey::parse(raw)?),
            None => None,
        };
        let ldap = LdapConfig::parse(get)?;
        if auth_method == AuthMethod::Ldap
            && let Some(ref server) = ldap.server
        {
            let is_ldaps = server.starts_with("ldaps://");
            if (!is_ldaps && !ldap.start_tls) || (is_ldaps && ldap.start_tls) {
                return Err(ConfigError::Invalid("LDAP_START_TLS"));
            }
        }
        let saml2 = Saml2Config::parse(get)?;
        let oidc = OidcConfig::parse(get)?;
        let social = SocialConfig::parse(get, &app_url)?;
        if social.github_login_only() {
            if auth_method != AuthMethod::Standard {
                return Err(ConfigError::Invalid(
                    "GITHUB_LOGIN_ONLY requires AUTH_METHOD=standard",
                ));
            }
            if app_key.is_none() {
                return Err(ConfigError::Invalid("APP_KEY is required for GITHUB_LOGIN_ONLY"));
            }
        }
        let otel = OtelConfig::parse(get)?;
        let embeddings = EmbeddingsConfig::parse(get)?;
        let iframe_sources = iframe_sources(get("ALLOWED_IFRAME_SOURCES"));
        // The typed, zeroizing wrappers above now own the only copies of these secrets.
        let values = scrubbed.take_without_secrets();
        Ok(Self {
            allow_robots,
            avatar_url,
            drawio,
            app_timezone,
            display_timezone,
            api_default_item_count,
            api_max_item_count,
            api_requests_per_min,
            ip_address_precision,
            allow_internal_ssr,
            export_pdf_command,
            export_pdf_command_timeout: Duration::from_secs(timeout),
            allow_untrusted_server_fetching,
            auto_lang_public,
            auth_method,
            auth_auto_initiate,
            app_key,
            ldap,
            saml2,
            oidc,
            social,
            mcp,
            otel,
            embeddings,
            iframe_sources,
            values,
            app_url,
            mount_path,
            prefix,
            db_kind,
            db_host,
            db_port,
            db_ssl_mode,
            db_ssl_ca,
            file_upload_limit_bytes,
            upload_spool_limit_bytes,
            image_storage,
            attachment_storage,
        })
    }

    /// Returns the crawler override, or `None` to follow site visibility.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("ALLOW_ROBOTS", "(false)")])?;
    /// assert_eq!(config.allow_robots(), Some(false));
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub const fn allow_robots(&self) -> Option<bool> {
        self.allow_robots
    }

    /// Returns the external avatar URL template if fetching is enabled.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("AVATAR_URL", "false")])?;
    /// assert_eq!(config.avatar_url(), None);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn avatar_url(&self) -> Option<&str> {
        self.avatar_url.as_deref()
    }

    /// Validated OAuth and MCP server settings.
    pub fn mcp(&self) -> &crate::mcp::McpConfig {
        &self.mcp
    }

    pub(crate) fn app_url(&self) -> &Url {
        &self.app_url
    }

    /// Validated application time zone for calendar dates, UTC by default.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_TIMEZONE", "Pacific/Niue")])?;
    /// assert_eq!(config.app_timezone().iana_name(), Some("Pacific/Niue"));
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn app_timezone(&self) -> &jiff::tz::TimeZone {
        &self.app_timezone
    }

    /// Time zone for display timestamps, falling back to [Self::app_timezone].
    pub fn display_timezone(&self) -> &jiff::tz::TimeZone {
        &self.display_timezone
    }

    /// Validated session cookie name, defaulting to `oxshelf_session`.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("SESSION_COOKIE_NAME", "wiki")])?;
    /// assert_eq!(config.session_cookie_name(), "wiki");
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn session_cookie_name(&self) -> &str {
        self.get("SESSION_COOKIE_NAME")
            .unwrap_or(DEFAULT_SESSION_COOKIE_NAME)
    }

    /// Default listing page size, at least one.
    pub fn api_default_item_count(&self) -> u32 {
        self.api_default_item_count
    }

    /// Maximum listing page size, at least one.
    pub fn api_max_item_count(&self) -> u32 {
        self.api_max_item_count
    }

    /// Maximum requests per authenticated principal per minute.
    pub fn api_requests_per_min(&self) -> u32 {
        self.api_requests_per_min
    }

    /// Audit IP precision from zero (fully masked) to four (unmasked).
    pub fn ip_address_precision(&self) -> u8 {
        self.ip_address_precision
    }

    /// Raw BookStack host patterns for server-side requests.
    pub fn allowed_ssr_hosts(&self) -> &str {
        self.get("ALLOWED_SSR_HOSTS").unwrap_or("*")
    }

    /// Whether operators have explicitly enabled requests to internal hosts.
    pub fn allow_internal_ssr(&self) -> bool {
        self.allow_internal_ssr
    }

    /// Dedicated opt-in semantic embeddings configuration (disabled by default).
    pub const fn embeddings(&self) -> &EmbeddingsConfig {
        &self.embeddings
    }

    /// PDF paper size. Only the exact value `letter` switches from A4.
    pub fn export_page_size(&self) -> ExportPageSize {
        match self.get("EXPORT_PAGE_SIZE") {
            Some("letter") => ExportPageSize::Letter,
            _ => ExportPageSize::A4,
        }
    }

    /// Validated external PDF command, if enabled.
    pub fn export_pdf_command(&self) -> Option<&ExportPdfCommand> {
        self.export_pdf_command.as_ref()
    }

    /// External PDF command deadline in positive whole seconds (default 15).
    pub fn export_pdf_command_timeout(&self) -> Duration {
        self.export_pdf_command_timeout
    }

    /// Locates the configured wkhtmltopdf command, preferring a project-root file.
    /// The caller must enforce the untrusted-fetching gate before using this engine.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("WKHTMLTOPDF", "/usr/bin/wkhtmltopdf")])?;
    /// let root = tempfile::tempdir()?;
    /// assert_eq!(config.wkhtmltopdf_binary(root.path()).as_deref(), Some(std::path::Path::new("/usr/bin/wkhtmltopdf")));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn wkhtmltopdf_binary(&self, root: &Path) -> Option<PathBuf> {
        let bundled = root.join("wkhtmltopdf");
        if bundled.is_file() {
            Some(bundled)
        } else {
            enabled_setting(self.get("WKHTMLTOPDF").map(str::trim)).map(PathBuf::from)
        }
    }

    /// Whether PDF export permits server-side fetching of untrusted assets.
    pub fn allow_untrusted_server_fetching(&self) -> bool {
        self.allow_untrusted_server_fetching
    }

    /// Default color mode for guests and users without a saved preference.
    pub fn default_dark_mode(&self) -> bool {
        self.get("APP_DEFAULT_DARK_MODE")
            .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "(true)" | "1"))
    }

    /// Whether guest locale negotiation is enabled (default true).
    pub fn auto_lang_public(&self) -> bool {
        self.auto_lang_public
    }

    /// Configured MySQL/MariaDB TLS mode (`DB_SSL_MODE`).
    pub fn db_ssl_mode(&self) -> DbSslMode {
        self.db_ssl_mode
    }

    /// Configured custom MySQL/MariaDB CA bundle path (`DB_SSL_CA` or `MYSQL_ATTR_SSL_CA`).
    pub fn db_ssl_ca(&self) -> Option<&Path> {
        self.db_ssl_ca.as_deref()
    }

    /// Configured primary authentication method (`AUTH_METHOD`, default `standard`).
    pub fn auth_method(&self) -> AuthMethod {
        self.auth_method
    }

    /// Whether `AUTH_AUTO_INITIATE` is set.
    pub fn auth_auto_initiate(&self) -> bool {
        self.auth_auto_initiate
    }

    /// Returns whether login auto-initiation is active (`LoginService::shouldAutoInitiate`).
    ///
    /// Requires `AUTH_AUTO_INITIATE=true` with GitHub-only mode, or OIDC/SAML2
    /// with no active Socialite drivers.
    pub fn should_auto_initiate(&self) -> bool {
        self.auth_auto_initiate
            && (self.social.github_login_only()
                || (!self.social.has_active_drivers()
                    && matches!(self.auth_method, AuthMethod::Oidc | AuthMethod::Saml2)))
    }

    /// Validated Laravel `APP_KEY`, if configured.
    pub fn app_key(&self) -> Option<&AppKey> {
        self.app_key.as_ref()
    }

    /// Parsed LDAP configuration (`services.ldap`).
    pub fn ldap(&self) -> &LdapConfig {
        &self.ldap
    }

    /// Parsed SAML2 configuration (`saml2.php`).
    pub fn saml2(&self) -> &Saml2Config {
        &self.saml2
    }

    /// Parsed OIDC configuration (`oidc.php` plus `OIDC_ALLOWED_ALGS`).
    pub fn oidc(&self) -> &OidcConfig {
        &self.oidc
    }

    /// Parsed Socialite configuration for all 10 built-in drivers.
    pub fn social(&self) -> &SocialConfig {
        &self.social
    }

    /// Returns validated sources from the space-separated `ALLOWED_IFRAME_SOURCES` setting.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([
    ///     ("APP_ENV", "local"),
    ///     ("ALLOWED_IFRAME_SOURCES", "https://*.example.test"),
    /// ])?;
    /// assert_eq!(config.iframe_sources(), ["https://*.example.test"]);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn iframe_sources(&self) -> &[String] {
        &self.iframe_sources
    }

    /// Returns the enabled draw.io embed URL, or `None` if drawings are disabled.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DRAWIO", "false")])?;
    /// assert!(config.drawio().is_none());
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn drawio(&self) -> Option<&Url> {
        self.drawio.as_ref()
    }

    /// Returns the validated OpenTelemetry trace configuration.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
    /// assert!(config.otel().endpoint.is_none());
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn otel(&self) -> &OtelConfig {
        &self.otel
    }

    /// Reads a BookStack dotenv file with process environment overrides.
    ///
    /// An absent file permits environment-only configuration. Malformed files are rejected.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let file = match dotenvy::from_path_iter(path) {
            Ok(iter) => iter
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ConfigError::Dotenv)?,
            Err(dotenvy::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return Err(ConfigError::Dotenv),
        };
        Self::from_pairs(file.into_iter().chain(
            std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        ))
    }

    /// Reads an optional setting for another adapter.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// Returns the validated table prefix.
    pub fn table_prefix(&self) -> &TablePrefix {
        &self.prefix
    }

    /// Returns the router mount path, or an empty string at the site root.
    pub fn mount_path(&self) -> &str {
        &self.mount_path
    }

    /// Returns the multipart file-byte budget. `FILE_UPLOAD_SIZE_LIMIT` is set in MiB.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("FILE_UPLOAD_SIZE_LIMIT", "2")])?;
    /// assert_eq!(config.file_upload_limit_bytes(), 2 * 1024 * 1024);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn file_upload_limit_bytes(&self) -> u64 {
        self.file_upload_limit_bytes
    }

    /// Returns the total concurrent temporary upload spool budget in bytes (`OXSHELF_UPLOAD_SPOOL_LIMIT_MIB`, default 256 MiB).
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local"), ("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB", "128")])?;
    /// assert_eq!(config.upload_spool_limit_bytes(), 128 * 1024 * 1024);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn upload_spool_limit_bytes(&self) -> u64 {
        self.upload_spool_limit_bytes
    }

    /// The effective image disk after applying the `STORAGE_TYPE` fallback.
    pub fn image_storage(&self) -> StorageMode {
        self.image_storage
    }

    /// The effective attachment disk after applying the `STORAGE_TYPE` fallback.
    pub fn attachment_storage(&self) -> StorageMode {
        self.attachment_storage
    }

    /// Builds an absolute application URL from unescaped path segments.
    ///
    /// Segments are encoded individually. Dot and dot-dot are rejected so a
    /// generated path cannot escape the configured mount.
    pub fn url(&self, segments: &[&str]) -> Result<Url, ConfigError> {
        if segments.iter().any(|segment| matches!(*segment, "." | "..")) {
            return Err(ConfigError::Invalid("URL segment"));
        }
        let mut url = self.app_url.clone();
        if !segments.is_empty() {
            url.path_segments_mut()
                .map_err(|()| ConfigError::Invalid("APP_URL"))?
                .pop_if_empty()
                .extend(segments.iter().copied());
        }
        Ok(url)
    }

    /// Returns the selected database settings, including support for the v2 engines.
    ///
    /// ```
    /// use oxshelf_core::{config::OxShelfConfig, db::DbKind};
    /// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_CONNECTION", "sqlite")])?;
    /// assert_eq!(config.database().kind(), DbKind::Sqlite);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub const fn database(&self) -> DatabaseConfig<'_> {
        DatabaseConfig(self)
    }

    /// Opens a legacy MySQL-family connection without exposing its credential-bearing options.
    ///
    /// A configured `DB_SOCKET` takes precedence over TCP for the connection.
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let config = oxshelf_core::config::OxShelfConfig::load(".env")?;
    /// let connection = config.connect().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(&self) -> Result<MySqlConnection, sqlx::Error> {
        MySqlConnection::connect_with(&self.database_options()?).await
    }

    /// Opens a legacy MySQL-family pool without installing or upgrading any schema.
    /// Use [`DatabaseConfig::connect`] for typed v2 pools.
    ///
    /// ```no_run
    /// # async fn example(config: &oxshelf_core::config::OxShelfConfig) -> Result<(), sqlx::Error> {
    /// let pool = config.connect_pool().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect_pool(&self) -> Result<sqlx::MySqlPool, sqlx::Error> {
        sqlx::mysql::MySqlPoolOptions::new()
            .connect_with(self.database_options()?)
            .await
    }

    pub(crate) fn database_options(&self) -> sqlx::Result<MySqlConnectOptions> {
        if !self.db_kind.mysql_family() {
            return Err(sqlx::Error::Protocol(
                "this legacy connection method supports only MySQL and MariaDB; use database().connect()"
                    .into(),
            ));
        }
        let mut options = MySqlConnectOptions::new()
            .host(&self.db_host)
            .port(self.db_port)
            .database(self.get("DB_DATABASE").unwrap_or("bookstack"))
            .username(self.get("DB_USERNAME").unwrap_or("bookstack"))
            .password(self.get("DB_PASSWORD").unwrap_or_default())
            .charset("utf8mb4")
            .collation("utf8mb4_unicode_ci")
            .ssl_mode(self.db_ssl_mode.into_sqlx());
        if let Some(ca) = &self.db_ssl_ca {
            options = options.ssl_ca(ca);
        }
        Ok(match self.get("DB_SOCKET").filter(|value| !value.is_empty()) {
            Some(socket) => options.socket(socket),
            None => options,
        })
    }
}

fn iframe_sources(value: Option<&str>) -> Vec<String> {
    const DEFAULT: &str =
        "https://*.draw.io https://*.youtube.com https://*.youtube-nocookie.com https://*.vimeo.com";
    csp_sources(value.unwrap_or(DEFAULT), &[])
}

/// Strips a configured router `mount` prefix from a request path on a segment boundary.
///
/// Returns `None` when `path` does not fall inside `mount`.
///
/// ```
/// use oxshelf_core::config::relative_mount_path;
/// assert_eq!(relative_mount_path("/kb", "/kb"), Some("/"));
/// assert_eq!(relative_mount_path("/kb", "/kb/books"), Some("/books"));
/// assert_eq!(relative_mount_path("/kb", "/kbc"), None);
/// ```
pub fn relative_mount_path<'a>(mount: &str, path: &'a str) -> Option<&'a str> {
    let suffix = path.strip_prefix(mount)?;
    if suffix.is_empty() {
        Some("/")
    } else if suffix.starts_with('/') {
        Some(suffix)
    } else {
        None
    }
}

/// Percent-decodes a mount-relative path while rejecting encoded slashes, backslashes,
/// double-encoding (`%`), query/fragment delimiters, control characters, empty segments (`//`),
/// and `.` / `..` traversal segments.
///
/// ```
/// use oxshelf_core::config::decode_confined_path;
/// assert_eq!(decode_confined_path("/books/guide").as_deref(), Some("/books/guide"));
/// assert_eq!(decode_confined_path("/books/%2e%2e/secret"), None);
/// ```
pub fn decode_confined_path(path: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
    if decoded.contains(['\\', '%', '?', '#'])
        || decoded.contains("//")
        || decoded.chars().any(char::is_control)
        || decoded.split('/').any(|p| matches!(p, "." | ".."))
        || path.split('/').count() != decoded.split('/').count()
    {
        return None;
    }
    Some(decoded.into_owned())
}

/// Validates a same-origin redirect target (`intended` / `_return`) so it stays strictly inside
/// `mount`, contains no scheme/protocol-relative host, backslash, fragment, control characters,
/// double-encoding, or traversal segments, and does not redirect back into auth routes.
///
/// ```
/// use oxshelf_core::config::confine_redirect_target;
/// assert_eq!(
///     confine_redirect_target("/kb", "/kb/books/guide?view=list").as_deref(),
///     Some("/kb/books/guide?view=list")
/// );
/// assert_eq!(confine_redirect_target("/kb", "//evil.example/kb"), None);
/// assert_eq!(confine_redirect_target("/kb", "/kb/login"), None);
/// ```
pub fn confine_redirect_target(mount: &str, url: &str) -> Option<String> {
    if !url.starts_with('/')
        || url.starts_with("//")
        || url.contains(['\\', '#'])
        || url.chars().any(char::is_control)
    {
        return None;
    }
    let raw = url.split('?').next()?;
    let path = decode_confined_path(relative_mount_path(mount, raw)?)?;
    let all = percent_encoding::percent_decode_str(url).decode_utf8().ok()?;
    if all.contains(['\\', '%'])
        || all.chars().any(char::is_control)
        || path.contains("..")
        || matches!(
            path.split('/').nth(1),
            Some("login" | "logout" | "register" | "password" | "mfa" | "oidc" | "saml2")
        )
    {
        return None;
    }
    Some(url.into())
}

/// Filters a CSP source list to hosts, HTTP(S) schemes and context-specific safe keywords.
pub fn csp_sources(value: &str, keywords: &[&str]) -> Vec<String> {
    static HOST_SOURCE: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        // Accept HTTP(S) host-sources with optional wildcard, port and path.
        // An allow-list of characters prevents both directive and header injection.
        regex::Regex::new(
            r"\A(?:(?i:https?)://)?(?:\*\.)?[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*(?::(?:[0-9]{1,5}|\*))?(?:/[a-zA-Z0-9/._~%!$&()*+=:@-]*)?\z",
        )
        .ok()
    });
    let value = value.trim_matches(' ');
    if value == "*" {
        return vec!["*".into()];
    }
    value
        .split(' ')
        .filter(|token| {
            keywords.contains(token)
                || matches!(*token, "http:" | "https:")
                || HOST_SOURCE
                    .as_ref()
                    .is_some_and(|pattern| pattern.is_match(token))
        })
        .map(str::to_owned)
        .collect()
}

fn drawio_url(value: Option<&str>, disable_external: Option<&str>) -> Result<Option<Url>, ConfigError> {
    fn flag(value: &str) -> Option<bool> {
        match value.to_ascii_lowercase().as_str() {
            "true" | "(true)" | "1" => Some(true),
            "false" | "(false)" | "0" => Some(false),
            _ => None,
        }
    }

    let default = "https://embed.diagrams.net/?embed=1&proto=json&spin=1&configure=1";
    let value = match value {
        Some(value) => match flag(value) {
            Some(true) => default,
            Some(false) => return Ok(None),
            None => value,
        },
        None if disable_external.and_then(flag) == Some(true) => return Ok(None),
        None => default,
    };
    Url::parse(value)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && value
                    .split_once("://")
                    .is_some_and(|(_, rest)| !rest.starts_with('/'))
                && !value.contains('\\')
                && !value.chars().any(|c| c.is_control() || c.is_whitespace())
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
        .map(Some)
        .ok_or(ConfigError::Invalid("DRAWIO"))
}

/// A borrowed view of the effective database connection settings.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_CONNECTION", "pgsql")])?;
/// assert_eq!(config.database().url()?.port(), Some(5432));
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
#[derive(Clone, Copy)]
pub struct DatabaseConfig<'a>(&'a OxShelfConfig);

impl DatabaseConfig<'_> {
    /// Returns the configured dialect.
    ///
    /// ```
    /// use oxshelf_core::{config::OxShelfConfig, db::DbKind};
    /// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_CONNECTION", "mariadb")])?;
    /// assert_eq!(config.database().kind(), DbKind::MariaDb);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub const fn kind(self) -> DbKind {
        self.0.db_kind
    }

    /// Builds a SQLx connection URL. The URL can contain credentials. Do not log it.
    ///
    /// For SQLite, `DB_DATABASE` is a filesystem path and defaults to `oxshelf.sqlite`.
    ///
    /// ```
    /// use oxshelf_core::config::OxShelfConfig;
    /// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_CONNECTION", "postgresql"), ("DB_DATABASE", "wiki")])?;
    /// assert_eq!(config.database().url()?.path(), "/wiki");
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn url(self) -> Result<Url, ConfigError> {
        use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

        // Encode delimiter characters, including literal percent signs, while retaining
        // readable database names and path segments. SQLx decodes components once.
        const COMPONENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'.')
            .remove(b'_')
            .remove(b'~');
        const PATH: &percent_encoding::AsciiSet = &COMPONENT.remove(b'/');
        let cfg = self.0;
        if self.kind() == DbKind::Sqlite {
            let path = cfg.get("DB_DATABASE").unwrap_or("oxshelf.sqlite");
            if path.is_empty() || path == ":memory:" {
                return Err(ConfigError::Invalid("DB_DATABASE"));
            }
            let path = utf8_percent_encode(path, PATH);
            return Url::parse(&format!("sqlite://{path}?mode=rwc"))
                .map_err(|_| ConfigError::Invalid("DB_DATABASE"));
        }
        let pg = self.kind() == DbKind::Postgres;
        let mut url = Url::parse(if pg {
            "postgres://localhost"
        } else {
            "mysql://localhost"
        })
        .map_err(|_| ConfigError::Invalid("DB_CONNECTION"))?;
        let ipv6;
        let host = if cfg.db_host.contains(':') {
            ipv6 = format!("[{}]", cfg.db_host);
            &ipv6
        } else {
            &cfg.db_host
        };
        url.set_host(Some(host))
            .map_err(|_| ConfigError::Invalid("DB_HOST"))?;
        url.set_port(Some(cfg.db_port))
            .map_err(|()| ConfigError::Invalid("DB_PORT"))?;
        let username =
            utf8_percent_encode(cfg.get("DB_USERNAME").unwrap_or("bookstack"), COMPONENT).to_string();
        url.set_username(&username)
            .map_err(|()| ConfigError::Invalid("DB_USERNAME"))?;
        if let Some(password) = cfg.get("DB_PASSWORD") {
            let password = utf8_percent_encode(password, COMPONENT).to_string();
            url.set_password(Some(&password))
                .map_err(|()| ConfigError::Invalid("DB_PASSWORD"))?;
        }
        let db = utf8_percent_encode(cfg.get("DB_DATABASE").unwrap_or("bookstack"), COMPONENT);
        url.set_path(&format!("/{db}"));
        let (mysql_mode, pg_mode) = match cfg.db_ssl_mode {
            DbSslMode::Disabled => ("disabled", "disable"),
            DbSslMode::Preferred => ("preferred", "prefer"),
            DbSslMode::Required => ("required", "require"),
            DbSslMode::VerifyCa => ("verify_ca", "verify-ca"),
            DbSslMode::VerifyIdentity => ("verify_identity", "verify-full"),
        };
        let mut query = url.query_pairs_mut();
        if pg {
            query.append_pair("sslmode", pg_mode);
        } else {
            query
                .append_pair("ssl-mode", mysql_mode)
                .append_pair("charset", "utf8mb4")
                .append_pair("collation", "utf8mb4_unicode_ci");
        }
        if let Some(ca) = &cfg.db_ssl_ca {
            query.append_pair(if pg { "sslrootcert" } else { "ssl-ca" }, &ca.to_string_lossy());
        }
        if let Some(socket) = cfg.get("DB_SOCKET").filter(|value| !value.is_empty()) {
            query.append_pair(if pg { "host" } else { "socket" }, socket);
        }
        drop(query);
        Ok(url)
    }

    /// Opens a typed pool without installing or modifying the database schema.
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxshelf_core::config::OxShelfConfig;
    /// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_CONNECTION", "sqlite")])?;
    /// let pool = config.database().connect(4).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(self, max_connections: u32) -> sqlx::Result<DbPool> {
        if self.kind().mysql_family() {
            let pool = sqlx::mysql::MySqlPoolOptions::new()
                .max_connections(max_connections)
                .connect_with(self.0.database_options()?)
                .await?;
            DbPool::detect_mysql(pool).await
        } else {
            let url = self
                .url()
                .map_err(|error| sqlx::Error::Configuration(Box::new(error)))?;
            DbPool::connect(self.kind(), url.as_str(), max_connections).await
        }
    }
}

fn database_host(value: &str) -> Result<(&str, Option<&str>), ConfigError> {
    let bad_host = ConfigError::Invalid("DB_HOST");
    if let Some(bracketed) = value.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']').ok_or(bad_host)?;
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(ConfigError::Invalid("DB_HOST"));
        }
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':').ok_or(ConfigError::Invalid("DB_HOST"))?)
        };
        return Ok((host, port));
    }
    if value.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok((value, None));
    }
    let (host, port) = value
        .split_once(':')
        .map_or((value, None), |(host, port)| (host, Some(port)));
    if host.is_empty() {
        return Err(bad_host);
    }
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_urls_and_legacy_connect_options() -> Result<(), Box<dyn std::error::Error>> {
        use percent_encoding::percent_decode_str;
        use std::str::FromStr as _;

        for (driver, kind, port) in [
            ("mysql", DbKind::MySql, 3306),
            ("mariadb", DbKind::MariaDb, 3306),
            ("pgsql", DbKind::Postgres, 5432),
            ("postgres", DbKind::Postgres, 5432),
            ("postgresql", DbKind::Postgres, 5432),
        ] {
            let config = OxShelfConfig::from_pairs([
                ("APP_ENV", "local"),
                ("DB_CONNECTION", driver),
                ("DB_USERNAME", "wiki+app@local"),
                ("DB_DATABASE", "wiki/archive+%"),
            ])?;
            let database = config.database();
            assert_eq!(database.kind(), kind);
            let url = database.url()?;
            assert_eq!(url.port(), Some(port));
            assert_eq!(
                percent_decode_str(url.username()).decode_utf8()?,
                "wiki+app@local"
            );
            assert_eq!(percent_decode_str(url.path()).decode_utf8()?, "/wiki/archive+%");
            assert_eq!(config.database_options().is_ok(), kind.mysql_family());
        }
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "local"),
            ("DB_CONNECTION", "sqlite"),
            ("DB_DATABASE", "/tmp/wiki #1%?.sqlite"),
        ])?;
        let url = config.database().url()?;
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(url.as_str())?;
        assert_eq!(options.get_filename(), Path::new("/tmp/wiki #1%?.sqlite"));
        assert!(config.database_options().is_err());
        Ok(())
    }

    #[test]
    fn export_defaults_and_disabled_settings() -> Result<(), ConfigError> {
        for value in ["", "false", "(FALSE)", "0"] {
            let config = OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("EXPORT_PDF_COMMAND", value),
                ("EXPORT_PAGE_SIZE", "unknown"),
            ])?;
            assert_eq!(config.export_page_size(), ExportPageSize::A4);
            assert_eq!(config.export_pdf_command_timeout(), Duration::from_secs(15));
            assert!(config.export_pdf_command().is_none());
            assert!(!config.allow_untrusted_server_fetching());
            assert!(config.auto_lang_public());
        }
        let no_settings = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
        assert!(no_settings.export_pdf_command().is_none());
        assert_eq!(no_settings.export_page_size(), ExportPageSize::A4);
        Ok(())
    }

    #[test]
    fn literal_pdf_argv_and_validated_settings() -> Result<(), Box<dyn std::error::Error>> {
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("EXPORT_PAGE_SIZE", "letter"),
            (
                "EXPORT_PDF_COMMAND",
                " /opt/pdf\t--input={input_html_path} {output_pdf_path} ",
            ),
            ("EXPORT_PDF_COMMAND_TIMEOUT", "900"),
            ("ALLOW_UNTRUSTED_SERVER_FETCHING", "(true)"),
            ("APP_AUTO_LANG_PUBLIC", "false"),
        ])?;
        let command = config.export_pdf_command().ok_or("command missing")?;
        assert_eq!(command.executable(), "/opt/pdf");
        assert_eq!(command.args(), ["--input={input_html_path}", "{output_pdf_path}"]);
        assert_eq!(config.export_page_size(), ExportPageSize::Letter);
        assert_eq!(config.export_pdf_command_timeout(), Duration::from_secs(900));
        assert!(config.allow_untrusted_server_fetching());
        assert!(!config.auto_lang_public());
        assert_eq!(
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("EXPORT_PDF_COMMAND_TIMEOUT", "1")])?
                .export_pdf_command_timeout(),
            Duration::from_secs(1)
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_export_settings() {
        for (key, values) in [
            ("EXPORT_PDF_COMMAND_TIMEOUT", &["0", "-1", "15s"][..]),
            ("ALLOW_UNTRUSTED_SERVER_FETCHING", &["yes", "nope"]),
            ("APP_AUTO_LANG_PUBLIC", &["2"]),
            (
                "EXPORT_PDF_COMMAND",
                &[
                    "-pdf",
                    "pdf\0 arg",
                    "pdf\n",
                    "pdf 'quoted'",
                    "pdf | other",
                    "pdf && other",
                    "pdf; other",
                    "pdf > file",
                    "pdf `other`",
                    "pdf $(other)",
                ],
            ),
        ] {
            for value in values {
                assert!(
                    matches!(
                        OxShelfConfig::from_pairs([("APP_ENV", "testing"), (key, *value)]),
                        Err(ConfigError::Invalid(named)) if named == key
                    ),
                    "{key} accepted {value:?}"
                );
            }
        }
    }

    #[test]
    fn wkhtmltopdf_bundle_precedes_environment_path() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("WKHTMLTOPDF", "/opt/pdf")])?;
        assert_eq!(config.wkhtmltopdf_binary(root.path()), Some("/opt/pdf".into()));
        for value in ["", "false", "(FALSE)", "0"] {
            let disabled = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("WKHTMLTOPDF", value)])?;
            assert_eq!(disabled.wkhtmltopdf_binary(root.path()), None);
        }
        let bundled = root.path().join("wkhtmltopdf");
        std::fs::write(&bundled, b"fixture")?;
        assert_eq!(config.wkhtmltopdf_binary(root.path()), Some(bundled.clone()));
        let disabled = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("WKHTMLTOPDF", "false")])?;
        assert_eq!(disabled.wkhtmltopdf_binary(root.path()), Some(bundled));
        Ok(())
    }

    #[test]
    fn debug_redacts_environment() -> Result<(), ConfigError> {
        let secrets = [
            ("DB_PASSWORD", "db-secret-fixture"),
            ("MAIL_PASSWORD", "mail-secret-fixture"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("OTHER_TOKEN", "unknown-secret-fixture"),
        ];
        let config = OxShelfConfig::from_pairs(secrets.into_iter().chain([("APP_ENV", "testing")]))?;
        let debug = format!("{config:?}");
        for (name, value) in secrets {
            assert!(!debug.contains(name));
            assert!(!debug.contains(value));
        }
        assert!(debug.contains("[REDACTED]"));
        Ok(())
    }

    #[test]
    fn dotenv_and_url() -> Result<(), Box<dyn std::error::Error>> {
        let source = b"APP_URL='https://wiki.example.test/team/kb/'\nDB_PASSWORD=\"quoted # value\"\nDB_TABLE_PREFIX=bs_\n";
        let pairs = dotenvy::from_read_iter(&source[..]).collect::<Result<Vec<_>, _>>()?;
        let config = OxShelfConfig::from_pairs(pairs)?;
        assert_eq!(config.get("DB_PASSWORD"), Some("quoted # value"));
        assert_eq!(config.table_prefix().as_str(), "bs_");
        assert_eq!(config.mount_path(), "/team/kb");
        assert_eq!(config.file_upload_limit_bytes(), 50 * 1024 * 1024);
        assert_eq!(
            config.url(&["books", "a b/c"])?.as_str(),
            "https://wiki.example.test/team/kb/books/a%20b%2Fc"
        );
        assert_eq!(config.url(&[])?.path(), "/team/kb/");
        assert!(config.url(&[".."]).is_err());
        Ok(())
    }

    #[test]
    fn bookstack_hosts_allow_an_inline_port() -> Result<(), ConfigError> {
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("DB_HOST", "database:3308"),
            ("DB_PORT", "3309"),
        ])?;
        assert_eq!((config.db_host.as_str(), config.db_port), ("database", 3308));
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("DB_HOST", "[::1]:3310")])?;
        assert_eq!((config.db_host.as_str(), config.db_port), ("::1", 3310));
        assert!(OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("DB_HOST", "[bad]:3310")]).is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_options() {
        assert!(OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("DB_PORT", "0")]).is_err());
        assert!(
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("FILE_UPLOAD_SIZE_LIMIT", "0")]).is_err()
        );
        assert!(
            OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("FILE_UPLOAD_SIZE_LIMIT", "18446744073709551615")
            ])
            .is_err()
        );
        assert!(
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("FILE_UPLOAD_SIZE_LIMIT", "257")]).is_err()
        );
        assert!(
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB", "0")])
                .is_err()
        );
        assert!(
            OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("FILE_UPLOAD_SIZE_LIMIT", "64"),
                ("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB", "32")
            ])
            .is_err()
        );
        assert!(OxShelfConfig::from_pairs([("APP_URL", "file:///tmp")]).is_err());
        assert!(OxShelfConfig::from_pairs([("APP_URL", "https://wiki.test/{x}")]).is_err());
        assert!(
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("DB_TABLE_PREFIX", "bad-prefix")]).is_err()
        );
    }
}

#[cfg(test)]
mod iframe_tests {
    use super::iframe_sources;

    #[test]
    fn iframe_sources_only_accept_safe_source_expressions() {
        let sources = iframe_sources(Some(concat!(
            "https://*.example.test:*/embed localhost:8080 videos.example.test ",
            "https://evil.test; 'unsafe-inline' https://evil.test/\nscript-src ",
            "https://evil.test/a,default-src https://evil.test/\tvalue ",
            "data: javascript: file:///tmp https://u@evil.test ",
            "https://evil.test/\r https://evil.test/\" *",
        )));
        assert_eq!(
            sources,
            [
                "https://*.example.test:*/embed",
                "localhost:8080",
                "videos.example.test"
            ]
        );
        assert_eq!(iframe_sources(Some(" * ")), ["*"]);
    }
}

#[cfg(test)]
mod m3_tests {
    use super::*;

    #[test]
    fn api_and_activity_config() -> Result<(), ConfigError> {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
        assert_eq!(config.api_default_item_count(), 100);
        assert_eq!(config.api_max_item_count(), 500);
        assert_eq!(config.api_requests_per_min(), 180);
        assert_eq!(config.ip_address_precision(), 4);
        assert_eq!(config.allowed_ssr_hosts(), "*");
        assert!(!config.allow_internal_ssr());

        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("API_DEFAULT_ITEM_COUNT", "0"),
            ("API_MAX_ITEM_COUNT", "0"),
            ("API_REQUESTS_PER_MIN", "1"),
            ("IP_ADDRESS_PRECISION", "-17"),
            ("ALLOWED_SSR_HOSTS", "*.example.test"),
            ("OXSHELF_ALLOW_INTERNAL_SSR", "true"),
        ])?;
        assert_eq!(config.api_default_item_count(), 1);
        assert_eq!(config.api_max_item_count(), 1);
        assert_eq!(config.api_requests_per_min(), 1);
        assert_eq!(config.ip_address_precision(), 0);
        assert_eq!(config.allowed_ssr_hosts(), "*.example.test");
        assert!(config.allow_internal_ssr());
        assert_eq!(
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("IP_ADDRESS_PRECISION", "30")])?
                .ip_address_precision(),
            4
        );
        for (key, value) in [
            ("APP_TIMEZONE", "Not/AZone"),
            ("SESSION_COOKIE_NAME", ""),
            ("SESSION_COOKIE_NAME", "invalid name"),
            ("SESSION_COOKIE_NAME", "invalid;name"),
            ("SESSION_COOKIE_NAME", "name=value"),
            ("SESSION_COOKIE_NAME", "café"),
            ("API_DEFAULT_ITEM_COUNT", "bad"),
            ("API_MAX_ITEM_COUNT", "-1"),
            ("API_REQUESTS_PER_MIN", "4.5"),
            ("IP_ADDRESS_PRECISION", "full"),
            ("ALLOWED_SSR_HOSTS", "a\nb"),
            ("OXSHELF_ALLOW_INTERNAL_SSR", "maybe"),
        ] {
            assert!(
                matches!(OxShelfConfig::from_pairs([("APP_ENV", "testing"), (key, value)]), Err(ConfigError::Invalid(name)) if name == key)
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod m5_tests {
    use super::*;

    #[test]
    fn m5_defaults_and_auto_initiate() -> Result<(), ConfigError> {
        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
        assert_eq!(cfg.auth_method(), AuthMethod::Standard);
        assert!(!cfg.auth_auto_initiate());
        assert!(!cfg.should_auto_initiate());
        assert!(cfg.app_key().is_none());

        assert!(cfg.ldap().server.is_none());
        assert!(cfg.ldap().is_anonymous_bind());
        assert_eq!(cfg.ldap().user_filter, "(&(uid={user}))");
        assert_eq!(cfg.ldap().id_attribute, "uid");
        assert_eq!(cfg.ldap().email_attribute, "mail");
        assert_eq!(cfg.ldap().display_name_attributes, vec!["cn"]);
        assert_eq!(cfg.ldap().group_attribute, "memberOf");
        assert!(!cfg.ldap().user_to_groups);
        assert!(!cfg.ldap().remove_from_groups);
        assert!(cfg.ldap().start_tls);

        assert_eq!(cfg.saml2().name, "SSO");
        assert_eq!(cfg.saml2().email_attribute, "email");
        assert_eq!(cfg.saml2().display_name_attributes, vec!["username"]);
        assert!(cfg.saml2().external_id_attribute.is_none());
        assert_eq!(cfg.saml2().group_attribute, "group");
        assert_eq!(cfg.saml2().idp_authn_context, Saml2AuthnContext::Default);
        assert!(!cfg.saml2().authn_requests_signed);
        assert!(!cfg.saml2().logout_request_signed);
        assert!(!cfg.saml2().logout_response_signed);

        assert_eq!(cfg.oidc().name, "SSO");
        assert_eq!(cfg.oidc().display_name_claims, vec!["name"]);
        assert_eq!(cfg.oidc().external_id_claim, "sub");
        assert_eq!(cfg.oidc().groups_claim, "groups");
        assert_eq!(cfg.oidc().end_session_endpoint, OidcEndSessionEndpoint::Disabled);
        assert_eq!(cfg.oidc().allowed_algs, vec![OidcAlg::Rs256]);
        assert!(!cfg.oidc().fetch_avatar);

        assert_eq!(cfg.social().active_drivers().len(), 0);
        assert!(!cfg.social().google_select_account);

        // Auto-initiate requires OIDC or SAML2 AND zero active social drivers.
        let oidc_auto = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("AUTH_METHOD", "oidc"),
            ("AUTH_AUTO_INITIATE", "true"),
        ])?;
        assert!(oidc_auto.should_auto_initiate());

        let saml_auto = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("AUTH_METHOD", "saml2"),
            ("AUTH_AUTO_INITIATE", "1"),
        ])?;
        assert!(saml_auto.should_auto_initiate());

        let ldap_auto = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("AUTH_METHOD", "ldap"),
            ("AUTH_AUTO_INITIATE", "true"),
        ])?;
        assert!(!ldap_auto.should_auto_initiate());

        let oidc_with_social = OxShelfConfig::from_pairs([
            ("APP_URL", "https://wiki.example.test"),
            ("AUTH_METHOD", "oidc"),
            ("AUTH_AUTO_INITIATE", "true"),
            ("GITHUB_APP_ID", "gh-id"),
            ("GITHUB_APP_SECRET", "gh-secret"),
        ])?;
        assert!(oidc_with_social.social().has_active_drivers());
        assert!(!oidc_with_social.should_auto_initiate());
        Ok(())
    }

    #[test]
    fn parses_all_m5_settings_and_redacts_all_secrets() -> Result<(), ConfigError> {
        let app_key_b64 = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
        let raw_32_key = "0123456789abcdef0123456789abcdef";
        let raw_cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_KEY", raw_32_key)])?;
        assert_eq!(
            raw_cfg.app_key().map(AppKey::as_bytes),
            Some(b"0123456789abcdef0123456789abcdef")
        );

        let pairs = [
            ("APP_URL", "https://wiki.example.test/kb"),
            ("APP_KEY", app_key_b64),
            ("AUTH_METHOD", "oidc"),
            ("AUTH_AUTO_INITIATE", "true"),
            // LDAP
            ("LDAP_SERVER", "ldap.example.test:389"),
            ("LDAP_DUMP_USER_DETAILS", "true"),
            ("LDAP_DUMP_USER_GROUPS", "1"),
            ("LDAP_DN", "cn=reader,dc=example,dc=test"),
            ("LDAP_PASS", "ldap-super-secret-value"),
            ("LDAP_BASE_DN", "ou=users,dc=example,dc=test"),
            ("LDAP_USER_FILTER", "(&(sAMAccountName=${user}))"),
            ("LDAP_VERSION", "3"),
            ("LDAP_ID_ATTRIBUTE", "BIN;objectGUID"),
            ("LDAP_EMAIL_ATTRIBUTE", "userPrincipalName"),
            ("LDAP_DISPLAY_NAME_ATTRIBUTE", "givenName|sn"),
            ("LDAP_FOLLOW_REFERRALS", "true"),
            ("LDAP_USER_TO_GROUPS", "true"),
            ("LDAP_GROUP_ATTRIBUTE", "memberOf"),
            ("LDAP_REMOVE_FROM_GROUPS", "1"),
            ("LDAP_TLS_INSECURE", "false"),
            ("LDAP_TLS_CA_CERT", "/etc/ssl/certs/ca.pem"),
            ("LDAP_START_TLS", "true"),
            ("LDAP_THUMBNAIL_ATTRIBUTE", "thumbnailPhoto"),
            // SAML2
            ("SAML2_NAME", "Corp SAML"),
            ("SAML2_DUMP_USER_DETAILS", "false"),
            ("SAML2_EMAIL_ATTRIBUTE", "mail"),
            ("SAML2_DISPLAY_NAME_ATTRIBUTES", "firstName|lastName"),
            ("SAML2_EXTERNAL_ID_ATTRIBUTE", "uid"),
            ("SAML2_USER_TO_GROUPS", "true"),
            ("SAML2_GROUP_ATTRIBUTE", "roles"),
            ("SAML2_REMOVE_FROM_GROUPS", "true"),
            ("SAML2_AUTOLOAD_METADATA", "true"),
            ("SAML2_IDP_ENTITYID", "https://idp.example.test/metadata.xml"),
            ("SAML2_IDP_SSO", "https://idp.example.test/sso"),
            ("SAML2_IDP_SLO", "https://idp.example.test/slo"),
            ("SAML2_IDP_x509", "MIIC-idp-cert"),
            ("SAML2_IDP_AUTHNCONTEXT", "urn:ctx:one urn:ctx:two"),
            ("SAML2_SP_x509", "MIIC-sp-cert"),
            ("SAML2_SP_x509_KEY", "saml-sp-private-key-secret"),
            (
                "SAML2_ONELOGIN_OVERRIDES",
                r#"{"strict":true,"sp":{"privateKey":"saml-override-private-key-secret"},"security":{"lowercaseUrlencoding":true,"rejectDeprecatedAlgorithm":false}}"#,
            ),
            // OIDC
            ("OIDC_NAME", "Corp OIDC"),
            ("OIDC_DUMP_USER_DETAILS", "false"),
            ("OIDC_DISPLAY_NAME_CLAIMS", "given_name|family_name"),
            ("OIDC_EXTERNAL_ID_CLAIM", "preferred_username"),
            ("OIDC_CLIENT_ID", "oxshelf-client"),
            ("OIDC_CLIENT_SECRET", "oidc-client-secret-value"),
            ("OIDC_ISSUER", "https://auth.example.test"),
            ("OIDC_ISSUER_DISCOVER", "true"),
            ("OIDC_PUBLIC_KEY", "file:///etc/oxshelf/oidc.pem"),
            ("OIDC_AUTH_ENDPOINT", "https://auth.example.test/authorize"),
            ("OIDC_TOKEN_ENDPOINT", "https://auth.example.test/token"),
            ("OIDC_USERINFO_ENDPOINT", "https://auth.example.test/userinfo"),
            ("OIDC_END_SESSION_ENDPOINT", "https://auth.example.test/logout"),
            ("OIDC_ADDITIONAL_SCOPES", " groups, offline_access , , "),
            ("OIDC_FETCH_AVATAR", "true"),
            ("OIDC_USER_TO_GROUPS", "true"),
            ("OIDC_GROUPS_CLAIM", "realm_access.roles"),
            ("OIDC_REMOVE_FROM_GROUPS", "true"),
            ("OIDC_ALLOWED_ALGS", "RS256, ES256, PS256, RS256"),
            // All 10 Socialite drivers + extras
            ("GOOGLE_APP_ID", "google-id"),
            ("GOOGLE_APP_SECRET", "google-secret-value"),
            ("GOOGLE_AUTO_REGISTER", "true"),
            ("GOOGLE_AUTO_CONFIRM_EMAIL", "1"),
            ("GOOGLE_SELECT_ACCOUNT", "true"),
            ("GITHUB_APP_ID", "github-id"),
            ("GITHUB_APP_SECRET", "github-secret-value"),
            ("FACEBOOK_APP_ID", "facebook-id"),
            ("FACEBOOK_APP_SECRET", "facebook-secret-value"),
            ("SLACK_APP_ID", "slack-id"),
            ("SLACK_APP_SECRET", "slack-secret-value"),
            ("TWITTER_APP_ID", "twitter-id"),
            ("TWITTER_APP_SECRET", "twitter-secret-value"),
            ("AZURE_APP_ID", "azure-id"),
            ("AZURE_APP_SECRET", "azure-secret-value"),
            ("AZURE_TENANT", "tenant-uuid"),
            ("OKTA_APP_ID", "okta-id"),
            ("OKTA_APP_SECRET", "okta-secret-value"),
            ("OKTA_BASE_URL", "https://org.okta.example.test"),
            ("GITLAB_APP_ID", "gitlab-id"),
            ("GITLAB_APP_SECRET", "gitlab-secret-value"),
            ("GITLAB_BASE_URI", "https://git.example.test"),
            ("TWITCH_APP_ID", "twitch-id"),
            ("TWITCH_APP_SECRET", "twitch-secret-value"),
            ("DISCORD_APP_ID", "discord-id"),
            ("DISCORD_APP_SECRET", "discord-secret-value"),
        ];

        let cfg = OxShelfConfig::from_pairs(pairs)?;
        assert_eq!(cfg.auth_method(), AuthMethod::Oidc);
        assert_eq!(cfg.ldap().server.as_deref(), Some("ldap://ldap.example.test:389"));
        assert!(!cfg.ldap().is_anonymous_bind());
        assert_eq!(cfg.ldap().version, Some(3));
        assert_eq!(cfg.ldap().display_name_attributes, vec!["givenName", "sn"]);
        assert!(cfg.ldap().start_tls);

        assert_eq!(cfg.saml2().name, "Corp SAML");
        assert!(cfg.saml2().authn_requests_signed);
        assert!(cfg.saml2().logout_request_signed);
        assert!(cfg.saml2().logout_response_signed);
        assert_eq!(
            cfg.saml2().idp_authn_context,
            Saml2AuthnContext::Explicit(vec!["urn:ctx:one".into(), "urn:ctx:two".into()])
        );
        assert_eq!(
            cfg.saml2()
                .overrides
                .security
                .as_ref()
                .and_then(|s| s.reject_deprecated_algorithm),
            Some(false)
        );

        assert_eq!(cfg.oidc().additional_scopes, vec!["groups", "offline_access"]);
        assert_eq!(
            cfg.oidc().allowed_algs,
            vec![OidcAlg::Rs256, OidcAlg::Es256, OidcAlg::Ps256]
        );
        assert_eq!(cfg.oidc().groups_claim, "realm_access.roles");
        assert!(matches!(
            cfg.oidc().end_session_endpoint,
            OidcEndSessionEndpoint::Url(_)
        ));

        assert_eq!(cfg.social().active_drivers().len(), 10);
        let google = cfg.social().driver(SocialDriver::Google);
        assert!(google.active);
        assert!(google.auto_register);
        assert!(google.auto_confirm_email);
        assert_eq!(
            google.redirect_uri.as_str(),
            "https://wiki.example.test/kb/login/service/google/callback"
        );
        assert!(cfg.social().google_select_account);
        assert_eq!(cfg.social().azure_tenant.as_deref(), Some("tenant-uuid"));
        assert_eq!(
            cfg.social().okta_base_url.as_ref().map(Url::as_str),
            Some("https://org.okta.example.test/")
        );
        assert_eq!(
            cfg.social().gitlab_base_uri.as_ref().map(Url::as_str),
            Some("https://git.example.test/")
        );

        // Verify EVERY secret is redacted in Debug on both root config and sub-configs.
        let debug_all = format!(
            "{cfg:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
            cfg.app_key(),
            cfg.ldap(),
            cfg.saml2(),
            cfg.oidc(),
            cfg.social()
        );
        for secret in [
            "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=",
            "ldap-super-secret-value",
            "saml-sp-private-key-secret",
            "saml-override-private-key-secret",
            "oidc-client-secret-value",
            "google-secret-value",
            "github-secret-value",
            "facebook-secret-value",
            "slack-secret-value",
            "twitter-secret-value",
            "azure-secret-value",
            "okta-secret-value",
            "gitlab-secret-value",
            "twitch-secret-value",
            "discord-secret-value",
        ] {
            assert!(
                !debug_all.contains(secret),
                "secret leaked in Debug output: {secret}"
            );
        }
        assert!(debug_all.contains("[REDACTED]"));
        // Raw copies are scrubbed from the settings map; only the typed wrappers hold them.
        for key in M5_SECRET_KEYS {
            assert!(
                cfg.get(key).is_none(),
                "raw secret still exposed via get(): {key}"
            );
        }
        assert_eq!(cfg.get("OIDC_CLIENT_ID"), Some("oxshelf-client"));
        assert_eq!(
            cfg.oidc().client_secret.as_ref().map(SecretString::expose),
            Some("oidc-client-secret-value")
        );
        assert!(
            cfg.saml2()
                .overrides
                .sp
                .as_ref()
                .is_some_and(|sp| sp.private_key.is_some())
        );
        Ok(())
    }

    #[test]
    fn social_driver_requires_truthy_app_url_id_and_secret() -> Result<(), ConfigError> {
        // Without APP_URL, social drivers stay inactive (matching services.callback_url = env('APP_URL', false)).
        let no_url = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("GOOGLE_APP_ID", "id"),
            ("GOOGLE_APP_SECRET", "sec"),
        ])?;
        assert!(!no_url.social().driver(SocialDriver::Google).active);

        // PHP-falsy "0" or "false" disables the driver.
        for falsy in ["", "0", "false", "(false)"] {
            let cfg = OxShelfConfig::from_pairs([
                ("APP_URL", "https://wiki.example.test"),
                ("GOOGLE_APP_ID", falsy),
                ("GOOGLE_APP_SECRET", "sec"),
            ])?;
            assert!(!cfg.social().driver(SocialDriver::Google).active);
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_m5_settings() {
        for (key, value) in [
            ("AUTH_METHOD", "oauth"),
            ("AUTH_METHOD", "STANDARD"),
            ("AUTH_AUTO_INITIATE", "yes"),
            ("APP_KEY", "too-short"),
            ("APP_KEY", "base64:not-valid-base64!!!"),
            ("APP_KEY", "base64:c2hvcnQ="),
            ("LDAP_VERSION", "4"),
            ("LDAP_START_TLS", "maybe"),
            ("LDAP_USER_TO_GROUPS", "yes"),
            ("SAML2_IDP_SSO", "javascript:alert(1)"),
            ("SAML2_IDP_SLO", "ftp://idp.example.test/slo"),
            ("SAML2_IDP_AUTHNCONTEXT", "   "),
            ("SAML2_ONELOGIN_OVERRIDES", "not-json"),
            ("SAML2_ONELOGIN_OVERRIDES", r#"{"strict":false}"#),
            (
                "SAML2_ONELOGIN_OVERRIDES",
                r#"{"security":{"wantXMLValidation":false}}"#,
            ),
            (
                "SAML2_ONELOGIN_OVERRIDES",
                r#"{"idp":{"certFingerprint":"aa:bb"}}"#,
            ),
            ("SAML2_ONELOGIN_OVERRIDES", r#"{"unknownKey":true}"#),
            ("OIDC_ISSUER", "http://insecure.example.test"),
            ("OIDC_AUTH_ENDPOINT", "http://insecure.example.test/auth"),
            ("OIDC_TOKEN_ENDPOINT", "http://insecure.example.test/token"),
            ("OIDC_USERINFO_ENDPOINT", "http://insecure.example.test/userinfo"),
            ("OIDC_END_SESSION_ENDPOINT", "http://insecure.example.test/logout"),
            ("OIDC_PUBLIC_KEY", "-----BEGIN PUBLIC KEY-----"),
            ("OIDC_PUBLIC_KEY", "file://"),
            ("OIDC_ALLOWED_ALGS", ""),
            ("OIDC_ALLOWED_ALGS", "none"),
            ("OIDC_ALLOWED_ALGS", "HS256"),
            ("OIDC_ALLOWED_ALGS", "RS256,HS256"),
            ("GOOGLE_AUTO_REGISTER", "enabled"),
            ("GITHUB_AUTO_CONFIRM_EMAIL", "2"),
            ("OKTA_BASE_URL", "not a url"),
            ("GITLAB_BASE_URI", "file:///etc/passwd"),
        ] {
            let result = OxShelfConfig::from_pairs([("APP_ENV", "testing"), (key, value)]);
            assert!(
                matches!(result, Err(ConfigError::Invalid(named)) if named == key),
                "expected ConfigError::Invalid({key:?}) for value {value:?}, got {result:?}"
            );
        }
        // SAML2_AUTOLOAD_METADATA requires SAML2_IDP_ENTITYID to be an https:// URL if set.
        for bad_metadata_url in [
            "urn:not-a-url",
            "http://idp.example.test/metadata.xml",
            "http://127.0.0.1:8080/metadata.xml",
        ] {
            assert!(
                matches!(
                    OxShelfConfig::from_pairs([
                        ("APP_ENV", "testing"),
                        ("SAML2_AUTOLOAD_METADATA", "true"),
                        ("SAML2_IDP_ENTITYID", bad_metadata_url),
                    ]),
                    Err(ConfigError::Invalid("SAML2_IDP_ENTITYID"))
                ),
                "expected SAML2_IDP_ENTITYID rejection for {bad_metadata_url}"
            );
        }

        // AUTH_METHOD=ldap rejects plaintext ldap:// with LDAP_START_TLS=false and conflicting ldaps:// + StartTLS.
        for pairs in [
            [
                ("APP_ENV", "testing"),
                ("AUTH_METHOD", "ldap"),
                ("LDAP_SERVER", "ldap://dir.example.test:389"),
                ("LDAP_START_TLS", "false"),
            ],
            [
                ("APP_ENV", "testing"),
                ("AUTH_METHOD", "ldap"),
                ("LDAP_SERVER", "dir.example.test"),
                ("LDAP_START_TLS", "false"),
            ],
            [
                ("APP_ENV", "testing"),
                ("AUTH_METHOD", "ldap"),
                ("LDAP_SERVER", "ldaps://dir.example.test:636"),
                ("LDAP_START_TLS", "true"),
            ],
        ] {
            assert!(
                matches!(
                    OxShelfConfig::from_pairs(pairs),
                    Err(ConfigError::Invalid("LDAP_START_TLS"))
                ),
                "expected LDAP_START_TLS rejection for {pairs:?}"
            );
        }
        // ldaps:// without explicit LDAP_START_TLS works seamlessly with implicit LDAPS.
        let ldaps_default = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("AUTH_METHOD", "ldap"),
            ("LDAP_SERVER", "ldaps://dir.example.test:636"),
        ]);
        assert!(matches!(ldaps_default, Ok(ref cfg) if !cfg.ldap().start_tls));
    }

    #[test]
    fn app_url_mount_rejects_empty_segments_and_keeps_login_redirect_same_origin() {
        for bad_url in [
            "https:/wiki.example.test/team/../docs",
            "https:wiki.example.test/team/../docs",
            "https:///wiki.example.test/docs",
            "https:\\\\wiki.example.test/docs",
            "https://wiki.example.test/team/.\t./docs",
        ] {
            assert!(
                matches!(
                    OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", bad_url)]),
                    Err(ConfigError::Invalid("APP_URL"))
                ),
                "expected APP_URL rejection for {bad_url:?}"
            );
        }

        for bad in [
            "https://wiki.example.test//evil.test",
            "https://wiki.example.test//evil.test/kb",
            "https://wiki.example.test//",
            "https://wiki.example.test/wiki//sub",
            "https://wiki.example.test/wiki//",
            "https://wiki.example.test/team/../docs",
            "https://wiki.example.test/./docs",
            "https://wiki.example.test/..",
            "https://wiki.example.test/docs/.",
            "https://wiki.example.test/%2e%2e/docs",
            "https://wiki.example.test/%2e/docs",
            "https://wiki.example.test/%2E%2E/docs",
            "https://wiki.example.test/docs/%2e",
            "https://wiki.example.test/team\\..\\docs",
        ] {
            assert!(
                matches!(
                    OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", bad)]),
                    Err(ConfigError::Invalid("APP_URL mount path"))
                ),
                "expected APP_URL mount rejection for {bad}"
            );
        }

        for good in [
            "https://wiki.example.test",
            "https://wiki.example.test/",
            "https://wiki.example.test/wiki",
            "https://wiki.example.test/wiki/",
            "https://wiki.example.test/org/docs",
            "https://wiki.example.test/org/docs/",
        ] {
            let Ok(cfg) = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", good)]) else {
                panic!("expected valid APP_URL {good}");
            };
            let login_location = format!("{}/login", cfg.mount_path());
            assert!(login_location.starts_with('/'));
            assert!(!login_location.starts_with("//"));
            let Ok(resolved) = cfg.app_url().join(&login_location) else {
                panic!("failed to join {login_location} onto {}", cfg.app_url());
            };
            assert_eq!(resolved.origin(), cfg.app_url().origin());
        }
    }

    #[test]
    fn database_ssl_mode_and_ca_defaults_and_validation() -> Result<(), ConfigError> {
        let default_cfg = OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
        assert_eq!(default_cfg.db_ssl_mode(), DbSslMode::Preferred);
        assert!(default_cfg.db_ssl_ca().is_none());

        let ca_default = OxShelfConfig::from_pairs([
            ("APP_ENV", "local"),
            ("MYSQL_ATTR_SSL_CA", "/etc/ssl/certs/db-ca.pem"),
        ])?;
        assert_eq!(ca_default.db_ssl_mode(), DbSslMode::VerifyCa);
        assert_eq!(
            ca_default.db_ssl_ca(),
            Some(Path::new("/etc/ssl/certs/db-ca.pem"))
        );

        let verify_id = OxShelfConfig::from_pairs([
            ("APP_ENV", "local"),
            ("DB_SSL_MODE", "verify-identity"),
            ("DB_SSL_CA", "/etc/ssl/certs/preferred.pem"),
            ("MYSQL_ATTR_SSL_CA", "/etc/ssl/certs/fallback.pem"),
        ])?;
        assert_eq!(verify_id.db_ssl_mode(), DbSslMode::VerifyIdentity);
        assert_eq!(
            verify_id.db_ssl_ca(),
            Some(Path::new("/etc/ssl/certs/preferred.pem"))
        );

        for (raw, expected) in [
            ("disabled", DbSslMode::Disabled),
            ("preferred", DbSslMode::Preferred),
            ("required", DbSslMode::Required),
            ("verify_ca", DbSslMode::VerifyCa),
            ("verify_identity", DbSslMode::VerifyIdentity),
        ] {
            let cfg = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_SSL_MODE", raw)])?;
            assert_eq!(cfg.db_ssl_mode(), expected);
        }

        assert!(matches!(
            OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_SSL_MODE", "relaxed")]),
            Err(ConfigError::Invalid("DB_SSL_MODE"))
        ));
        assert!(matches!(
            OxShelfConfig::from_pairs([
                ("APP_ENV", "local"),
                ("DB_SSL_MODE", "disabled"),
                ("DB_SSL_CA", "/etc/ssl/certs/db-ca.pem"),
            ]),
            Err(ConfigError::Invalid("DB_SSL_MODE"))
        ));
        assert!(matches!(
            OxShelfConfig::from_pairs([
                ("APP_ENV", "local"),
                ("DB_SSL_MODE", "disabled"),
                ("MYSQL_ATTR_SSL_CA", "/etc/ssl/certs/db-ca.pem"),
            ]),
            Err(ConfigError::Invalid("DB_SSL_MODE"))
        ));
        assert!(matches!(
            OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_SSL_CA", "/tmp/bad\ncrt")]),
            Err(ConfigError::Invalid("DB_SSL_CA"))
        ));
        Ok(())
    }
}
