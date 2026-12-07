//! BookStack environment mapping without changing the process environment.

use sqlx::{Connection, MySqlConnection, mysql::MySqlConnectOptions};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

use crate::schema::{InvalidPrefix, TablePrefix};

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
    /// The database table prefix was invalid.
    #[error(transparent)]
    Prefix(#[from] InvalidPrefix),
}

/// Effective disk chosen by the BookStack storage environment settings.
///
/// ```
/// use oxshelf_core::config::{OxShelfConfig, StorageMode};
/// let config = OxShelfConfig::from_pairs([("STORAGE_TYPE", "local_secure")])?;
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
/// let config = OxShelfConfig::from_pairs([("EXPORT_PAGE_SIZE", "letter")])?;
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
/// let config = OxShelfConfig::from_pairs([("EXPORT_PDF_COMMAND", "pdf {input_html_path} {output_pdf_path}")])?;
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

fn enabled_setting(value: Option<&str>) -> Option<&str> {
    value.filter(|word| !matches!(word.to_ascii_lowercase().as_str(), "" | "0" | "false" | "(false)"))
}

fn bool_setting(value: Option<&str>, key: &'static str, default: bool) -> Result<bool, ConfigError> {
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
    app_url: Url,
    mount_path: String,
    prefix: TablePrefix,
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
    /// Parses settings in order. A later entry overrides an earlier one.
    pub fn from_pairs<K, V>(pairs: impl IntoIterator<Item = (K, V)>) -> Result<Self, ConfigError>
    where
        K: Into<String>,
        V: Into<String>,
    {
        let values: BTreeMap<_, _> = pairs.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
        let get = |key| values.get(key).map(String::as_str);
        let mut app_url = Url::parse(get("APP_URL").unwrap_or("http://localhost"))
            .map_err(|_| ConfigError::Invalid("APP_URL"))?;
        if !matches!(app_url.scheme(), "http" | "https")
            || app_url.host_str().is_none()
            || !app_url.username().is_empty()
            || app_url.password().is_some()
            || app_url.query().is_some()
            || app_url.fragment().is_some()
        {
            return Err(ConfigError::Invalid("APP_URL"));
        }
        let mount_path = app_url.path().trim_end_matches('/').to_owned();
        if !mount_path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
        {
            return Err(ConfigError::Invalid("APP_URL mount path"));
        }
        app_url.set_path(&format!("{mount_path}/"));
        let prefix = TablePrefix::new(get("DB_TABLE_PREFIX").unwrap_or_default())?;
        let (db_host, host_port) = database_host(get("DB_HOST").unwrap_or("127.0.0.1"))?;
        let db_host = db_host.to_owned();
        let db_port = host_port
            .or_else(|| get("DB_PORT"))
            .unwrap_or("3306")
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or(ConfigError::Invalid("DB_PORT"))?;
        if !matches!(get("DB_CONNECTION"), None | Some("mysql" | "mariadb")) {
            return Err(ConfigError::Invalid("DB_CONNECTION"));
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
        Ok(Self {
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
            iframe_sources: iframe_sources(get("ALLOWED_IFRAME_SOURCES")),
            values,
            app_url,
            mount_path,
            prefix,
            db_host,
            db_port,
            file_upload_limit_bytes,
            upload_spool_limit_bytes,
            image_storage,
            attachment_storage,
        })
    }

    /// Validated application time zone for calendar dates, UTC by default.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_TIMEZONE", "Pacific/Niue")])?;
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
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("SESSION_COOKIE_NAME", "wiki")])?;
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
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("WKHTMLTOPDF", "/usr/bin/wkhtmltopdf")])?;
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

    /// Whether guest locale negotiation is enabled (default true).
    pub fn auto_lang_public(&self) -> bool {
        self.auto_lang_public
    }

    /// Returns validated sources from the space-separated `ALLOWED_IFRAME_SOURCES` setting.
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([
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
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("DRAWIO", "false")])?;
    /// assert!(config.drawio().is_none());
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn drawio(&self) -> Option<&Url> {
        self.drawio.as_ref()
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
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("FILE_UPLOAD_SIZE_LIMIT", "2")])?;
    /// assert_eq!(config.file_upload_limit_bytes(), 2 * 1024 * 1024);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn file_upload_limit_bytes(&self) -> u64 {
        self.file_upload_limit_bytes
    }

    /// Returns the total concurrent temporary upload spool budget in bytes (`OXSHELF_UPLOAD_SPOOL_LIMIT_MIB`, default 256 MiB).
    ///
    /// ```
    /// let config = oxshelf_core::config::OxShelfConfig::from_pairs([("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB", "128")])?;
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

    /// Opens a database connection without exposing its credential-bearing options.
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
        MySqlConnection::connect_with(&self.database_options()).await
    }

    pub(crate) fn database_options(&self) -> MySqlConnectOptions {
        let options = MySqlConnectOptions::new()
            .host(&self.db_host)
            .port(self.db_port)
            .database(self.get("DB_DATABASE").unwrap_or("bookstack"))
            .username(self.get("DB_USERNAME").unwrap_or("bookstack"))
            .password(self.get("DB_PASSWORD").unwrap_or_default())
            .charset("utf8mb4")
            .collation("utf8mb4_unicode_ci");
        match self.get("DB_SOCKET").filter(|value| !value.is_empty()) {
            Some(socket) => options.socket(socket),
            None => options,
        }
    }
}

fn iframe_sources(value: Option<&str>) -> Vec<String> {
    const DEFAULT: &str =
        "https://*.draw.io https://*.youtube.com https://*.youtube-nocookie.com https://*.vimeo.com";
    csp_sources(value.unwrap_or(DEFAULT), &[])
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
    fn export_defaults_and_disabled_settings() -> Result<(), ConfigError> {
        for value in ["", "false", "(FALSE)", "0"] {
            let config =
                OxShelfConfig::from_pairs([("EXPORT_PDF_COMMAND", value), ("EXPORT_PAGE_SIZE", "unknown")])?;
            assert_eq!(config.export_page_size(), ExportPageSize::A4);
            assert_eq!(config.export_pdf_command_timeout(), Duration::from_secs(15));
            assert!(config.export_pdf_command().is_none());
            assert!(!config.allow_untrusted_server_fetching());
            assert!(config.auto_lang_public());
        }
        let no_settings = OxShelfConfig::from_pairs([] as [(&str, &str); 0])?;
        assert!(no_settings.export_pdf_command().is_none());
        assert_eq!(no_settings.export_page_size(), ExportPageSize::A4);
        Ok(())
    }

    #[test]
    fn literal_pdf_argv_and_validated_settings() -> Result<(), Box<dyn std::error::Error>> {
        let config = OxShelfConfig::from_pairs([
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
            OxShelfConfig::from_pairs([("EXPORT_PDF_COMMAND_TIMEOUT", "1")])?.export_pdf_command_timeout(),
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
                        OxShelfConfig::from_pairs([(key, *value)]),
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
        let config = OxShelfConfig::from_pairs([("WKHTMLTOPDF", "/opt/pdf")])?;
        assert_eq!(config.wkhtmltopdf_binary(root.path()), Some("/opt/pdf".into()));
        for value in ["", "false", "(FALSE)", "0"] {
            let disabled = OxShelfConfig::from_pairs([("WKHTMLTOPDF", value)])?;
            assert_eq!(disabled.wkhtmltopdf_binary(root.path()), None);
        }
        let bundled = root.path().join("wkhtmltopdf");
        std::fs::write(&bundled, b"fixture")?;
        assert_eq!(config.wkhtmltopdf_binary(root.path()), Some(bundled.clone()));
        let disabled = OxShelfConfig::from_pairs([("WKHTMLTOPDF", "false")])?;
        assert_eq!(disabled.wkhtmltopdf_binary(root.path()), Some(bundled));
        Ok(())
    }

    #[test]
    fn debug_redacts_environment() -> Result<(), ConfigError> {
        let secrets = [
            ("DB_PASSWORD", "db-secret-fixture"),
            ("MAIL_PASSWORD", "mail-secret-fixture"),
            ("APP_KEY", "app-key-fixture"),
            ("OTHER_TOKEN", "unknown-secret-fixture"),
        ];
        let config = OxShelfConfig::from_pairs(secrets)?;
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
        let config = OxShelfConfig::from_pairs([("DB_HOST", "database:3308"), ("DB_PORT", "3309")])?;
        assert_eq!((config.db_host.as_str(), config.db_port), ("database", 3308));
        let config = OxShelfConfig::from_pairs([("DB_HOST", "[::1]:3310")])?;
        assert_eq!((config.db_host.as_str(), config.db_port), ("::1", 3310));
        assert!(OxShelfConfig::from_pairs([("DB_HOST", "[bad]:3310")]).is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_options() {
        assert!(OxShelfConfig::from_pairs([("DB_PORT", "0")]).is_err());
        assert!(OxShelfConfig::from_pairs([("FILE_UPLOAD_SIZE_LIMIT", "0")]).is_err());
        assert!(OxShelfConfig::from_pairs([("FILE_UPLOAD_SIZE_LIMIT", "18446744073709551615")]).is_err());
        assert!(OxShelfConfig::from_pairs([("FILE_UPLOAD_SIZE_LIMIT", "257")]).is_err());
        assert!(OxShelfConfig::from_pairs([("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB", "0")]).is_err());
        assert!(
            OxShelfConfig::from_pairs([
                ("FILE_UPLOAD_SIZE_LIMIT", "64"),
                ("OXSHELF_UPLOAD_SPOOL_LIMIT_MIB", "32")
            ])
            .is_err()
        );
        assert!(OxShelfConfig::from_pairs([("APP_URL", "file:///tmp")]).is_err());
        assert!(OxShelfConfig::from_pairs([("APP_URL", "https://wiki.test/{x}")]).is_err());
        assert!(OxShelfConfig::from_pairs([("DB_TABLE_PREFIX", "bad-prefix")]).is_err());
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
        let config = OxShelfConfig::from_pairs([] as [(&str, &str); 0])?;
        assert_eq!(config.api_default_item_count(), 100);
        assert_eq!(config.api_max_item_count(), 500);
        assert_eq!(config.api_requests_per_min(), 180);
        assert_eq!(config.ip_address_precision(), 4);
        assert_eq!(config.allowed_ssr_hosts(), "*");
        assert!(!config.allow_internal_ssr());

        let config = OxShelfConfig::from_pairs([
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
            OxShelfConfig::from_pairs([("IP_ADDRESS_PRECISION", "30")])?.ip_address_precision(),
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
                matches!(OxShelfConfig::from_pairs([(key, value)]), Err(ConfigError::Invalid(name)) if name == key)
            );
        }
        Ok(())
    }
}
