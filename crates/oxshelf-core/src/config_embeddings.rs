//! Opt-in embeddings configuration with dedicated egress controls and secret scrubbing.

use std::{fmt, time::Duration};

use url::Url;

use crate::config::{ConfigError, SecretString, bool_setting};

/// Hard upper bound on accepted embedding vector dimensions across all providers and databases.
pub const MAX_EMBEDDING_DIMENSIONS: usize = 4096;

/// Configured semantic embeddings provider backend.
///
/// Disabled (`None`) by default so OxShelf makes zero outbound embedding requests unless an
/// operator explicitly opts in.
///
/// ```
/// use oxshelf_core::config::EmbeddingsProviderKind;
/// assert_eq!(EmbeddingsProviderKind::default(), EmbeddingsProviderKind::None);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmbeddingsProviderKind {
    /// Embeddings disabled (default; pure lexical search, zero outbound requests).
    #[default]
    None,
    /// OpenAI-compatible `/v1/embeddings` JSON endpoint.
    OpenAiCompatible,
    /// Ollama `/api/embed` JSON endpoint.
    Ollama,
}

impl EmbeddingsProviderKind {
    /// Returns the canonical lowercase provider label.
    ///
    /// ```
    /// use oxshelf_core::config::EmbeddingsProviderKind;
    /// assert_eq!(EmbeddingsProviderKind::Ollama.as_str(), "ollama");
    /// ```
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OpenAiCompatible => "openai_compatible",
            Self::Ollama => "ollama",
        }
    }

    fn parse(raw: Option<&str>) -> Result<Self, ConfigError> {
        let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(Self::None);
        };
        match value.to_ascii_lowercase().as_str() {
            "none" | "false" | "off" => Ok(Self::None),
            "openai_compatible" | "openai-compatible" => Ok(Self::OpenAiCompatible),
            "ollama" => Ok(Self::Ollama),
            _ => Err(ConfigError::Invalid("EMBEDDINGS_PROVIDER")),
        }
    }
}

/// Dedicated embeddings egress and model configuration.
///
/// Settings here never widen BookStack's webhook `ALLOWED_SSR_HOSTS` or
/// `OXSHELF_ALLOW_INTERNAL_SSR` policy, and `api_key` is stored in a zeroizing wrapper whose
/// `Debug` output is always redacted.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
/// assert!(!config.embeddings().is_enabled());
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
#[derive(Clone)]
pub struct EmbeddingsConfig {
    provider: EmbeddingsProviderKind,
    endpoint: Option<Url>,
    api_key: Option<SecretString>,
    model: String,
    dimensions: Option<usize>,
    allow_internal: bool,
    allow_insecure_http: bool,
    timeout: Duration,
    min_similarity: f64,
}

impl fmt::Debug for EmbeddingsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_endpoint = self.endpoint.as_ref().map(|url| {
            if url.query().is_some() {
                let mut clean = url.clone();
                clean.set_query(None);
                format!("{clean}?[REDACTED]")
            } else {
                url.as_str().to_owned()
            }
        });
        f.debug_struct("EmbeddingsConfig")
            .field("provider", &self.provider)
            .field("endpoint", &redacted_endpoint)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .field("dimensions", &self.dimensions)
            .field("allow_internal", &self.allow_internal)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("timeout", &self.timeout)
            .field("min_similarity", &self.min_similarity)
            .finish()
    }
}

impl EmbeddingsConfig {
    pub(super) fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, ConfigError> {
        let provider = EmbeddingsProviderKind::parse(get("EMBEDDINGS_PROVIDER"))?;
        let allow_internal = bool_setting(
            get("EMBEDDINGS_ALLOW_INTERNAL"),
            "EMBEDDINGS_ALLOW_INTERNAL",
            false,
        )?;
        let allow_insecure_http = bool_setting(
            get("EMBEDDINGS_ALLOW_INSECURE_HTTP"),
            "EMBEDDINGS_ALLOW_INSECURE_HTTP",
            false,
        )?;
        let endpoint = match get("EMBEDDINGS_ENDPOINT")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => {
                if raw.chars().any(char::is_control) {
                    return Err(ConfigError::Invalid("EMBEDDINGS_ENDPOINT"));
                }
                let url = Url::parse(raw).map_err(|_| ConfigError::Invalid("EMBEDDINGS_ENDPOINT"))?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                {
                    return Err(ConfigError::Invalid("EMBEDDINGS_ENDPOINT"));
                }
                Some(url)
            }
            None => None,
        };
        let model = get("EMBEDDINGS_MODEL").map(str::trim).unwrap_or_default();
        if model.len() > 128 || model.chars().any(char::is_control) {
            return Err(ConfigError::Invalid("EMBEDDINGS_MODEL"));
        }
        let api_key = match get("EMBEDDINGS_API_KEY")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => {
                if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(ConfigError::Invalid("EMBEDDINGS_API_KEY"));
                }
                Some(SecretString::new(raw))
            }
            None => None,
        };
        let dimensions = match get("EMBEDDINGS_DIMENSIONS")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => {
                let value = raw
                    .parse::<usize>()
                    .map_err(|_| ConfigError::Invalid("EMBEDDINGS_DIMENSIONS"))?;
                if value == 0 {
                    None
                } else if value <= MAX_EMBEDDING_DIMENSIONS {
                    Some(value)
                } else {
                    return Err(ConfigError::Invalid("EMBEDDINGS_DIMENSIONS"));
                }
            }
            None => None,
        };
        let timeout_secs = match get("EMBEDDINGS_TIMEOUT_SECS")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => {
                let secs = raw
                    .parse::<u32>()
                    .map_err(|_| ConfigError::Invalid("EMBEDDINGS_TIMEOUT_SECS"))?;
                if (1..=120).contains(&secs) {
                    secs
                } else {
                    return Err(ConfigError::Invalid("EMBEDDINGS_TIMEOUT_SECS"));
                }
            }
            None => 15,
        };
        let min_similarity = match get("EMBEDDINGS_MIN_SIMILARITY")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => {
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| ConfigError::Invalid("EMBEDDINGS_MIN_SIMILARITY"))?;
                if value.is_finite() && (0.0..=1.0).contains(&value) {
                    value
                } else {
                    return Err(ConfigError::Invalid("EMBEDDINGS_MIN_SIMILARITY"));
                }
            }
            None => 0.25,
        };

        if provider != EmbeddingsProviderKind::None {
            let Some(ref url) = endpoint else {
                return Err(ConfigError::Invalid("EMBEDDINGS_ENDPOINT"));
            };
            if !allow_insecure_http && url.scheme() != "https" {
                return Err(ConfigError::Invalid("EMBEDDINGS_ENDPOINT"));
            }
            if model.is_empty() {
                return Err(ConfigError::Invalid("EMBEDDINGS_MODEL"));
            }
        }

        Ok(Self {
            provider,
            endpoint,
            api_key,
            model: model.to_owned(),
            dimensions,
            allow_internal,
            allow_insecure_http,
            timeout: Duration::from_secs(u64::from(timeout_secs)),
            min_similarity,
        })
    }

    /// Returns whether semantic embeddings are explicitly enabled.
    ///
    /// ```
    /// use oxshelf_core::config::OxShelfConfig;
    /// let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    /// assert!(!config.embeddings().is_enabled());
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub const fn is_enabled(&self) -> bool {
        !matches!(self.provider, EmbeddingsProviderKind::None)
    }

    /// Configured embeddings provider kind.
    pub const fn provider(&self) -> EmbeddingsProviderKind {
        self.provider
    }

    /// Validated operator-configured endpoint URL, when set.
    pub fn endpoint(&self) -> Option<&Url> {
        self.endpoint.as_ref()
    }

    /// Redacted bearer API key, when configured.
    pub fn api_key(&self) -> Option<&SecretString> {
        self.api_key.as_ref()
    }

    /// Configured embedding model identifier.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Optional enforced embedding vector dimension (`1..=4096`).
    pub const fn dimensions(&self) -> Option<usize> {
        self.dimensions
    }

    /// Whether operators explicitly permitted private/loopback IP resolution for embeddings.
    pub const fn allow_internal(&self) -> bool {
        self.allow_internal
    }

    /// Whether operators explicitly permitted plain `http://` for embeddings.
    pub const fn allow_insecure_http(&self) -> bool {
        self.allow_insecure_http
    }

    /// Total HTTP request timeout for one embedding batch call.
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Minimum cosine similarity for a page chunk to enter hybrid semantic ranking (`0.0..=1.0`).
    pub const fn min_similarity(&self) -> f64 {
        self.min_similarity
    }
}
