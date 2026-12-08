use super::{ConfigError, bool_setting};
use percent_encoding::percent_decode_str;
use reqwest::header::{HeaderName, HeaderValue};
use std::{collections::BTreeMap, fmt};
use url::Url;
use zeroize::Zeroizing;

/// Validated OpenTelemetry settings, with export disabled unless a collector is configured.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318")])?;
/// assert_eq!(config.otel().endpoint.as_ref().map(url::Url::as_str), Some("http://localhost:4318/v1/traces"));
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
pub struct OtelConfig {
    /// Full OTLP/HTTP trace collector URL, or `None` if export is disabled.
    pub endpoint: Option<Url>,
    headers: BTreeMap<String, Zeroizing<String>>,
    /// Name attached to the service resource.
    pub service_name: String,
    /// Additional resource attributes for exported traces.
    pub resource_attributes: BTreeMap<String, String>,
    /// Sampling strategy.
    pub sampler: OtelSampler,
    /// Validated ratio argument for ratio-based samplers.
    pub sampler_ratio: f64,
}

impl fmt::Debug for OtelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtelConfig")
            .field("enabled", &self.endpoint.is_some())
            .field("headers", &"[REDACTED]")
            .field("sampler", &self.sampler)
            .field("sampler_ratio", &self.sampler_ratio)
            .finish_non_exhaustive()
    }
}

/// Controls which traces are sampled before export.
///
/// ```
/// use oxshelf_core::config::{OtelSampler, OxShelfConfig};
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("OTEL_TRACES_SAMPLER", "always_off")])?;
/// assert_eq!(config.otel().sampler, OtelSampler::AlwaysOff);
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OtelSampler {
    /// Keep every trace.
    AlwaysOn,
    /// Keep no traces.
    AlwaysOff,
    /// Sample a fraction of traces by trace ID.
    TraceIdRatio,
    /// Follow the parent decision or keep traces that start here.
    #[default]
    ParentBasedAlwaysOn,
    /// Follow the parent decision or drop traces that start here.
    ParentBasedAlwaysOff,
    /// Follow the parent decision or sample roots by trace ID.
    ParentBasedTraceIdRatio,
}

impl OtelSampler {
    /// Returns the standard environment value for this sampler.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysOn => "always_on",
            Self::AlwaysOff => "always_off",
            Self::TraceIdRatio => "traceidratio",
            Self::ParentBasedAlwaysOn => "parentbased_always_on",
            Self::ParentBasedAlwaysOff => "parentbased_always_off",
            Self::ParentBasedTraceIdRatio => "parentbased_traceidratio",
        }
    }
}

impl OtelConfig {
    /// Returns collector headers with their decoded values. Do not log these secrets.
    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub(super) fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, ConfigError> {
        let disabled = bool_setting(get("OTEL_SDK_DISABLED"), "OTEL_SDK_DISABLED", false)?;
        let exporter = get("OTEL_TRACES_EXPORTER").unwrap_or("otlp").trim();
        if !exporter.eq_ignore_ascii_case("otlp") && !exporter.eq_ignore_ascii_case("none") {
            return Err(ConfigError::Invalid("OTEL_TRACES_EXPORTER"));
        }
        let base_key = "OTEL_EXPORTER_OTLP_ENDPOINT";
        let traces_key = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";
        let base = get(base_key).map(|raw| endpoint(raw, base_key)).transpose()?;
        let traces = get(traces_key).map(|raw| endpoint(raw, traces_key)).transpose()?;
        let endpoint = if disabled || exporter.eq_ignore_ascii_case("none") {
            None
        } else {
            traces.or_else(|| {
                base.map(|mut url| {
                    url.set_path(&format!("{}/v1/traces", url.path().trim_end_matches('/')));
                    url
                })
            })
        };

        let mut headers = BTreeMap::new();
        for key in ["OTEL_EXPORTER_OTLP_HEADERS", "OTEL_EXPORTER_OTLP_TRACES_HEADERS"] {
            for pair in pairs(get(key), key) {
                let (name, value) = pair?;
                let value = Zeroizing::new(value);
                let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| ConfigError::Invalid(key))?;
                HeaderValue::from_bytes(value.as_bytes()).map_err(|_| ConfigError::Invalid(key))?;
                headers.insert(name.as_str().to_owned(), value);
            }
        }
        let key = "OTEL_RESOURCE_ATTRIBUTES";
        let resource_attributes: BTreeMap<String, String> = pairs(get(key), key)
            .map(|pair| pair.map(|(name, value)| (name.to_owned(), value)))
            .collect::<Result<_, ConfigError>>()?;
        let service_name = get("OTEL_SERVICE_NAME")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or_else(|| {
                resource_attributes
                    .get("service.name")
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            })
            .or_else(|| get("APP_NAME").map(str::trim).filter(|name| !name.is_empty()))
            .unwrap_or("oxshelf")
            .to_owned();
        let sampler = match get("OTEL_TRACES_SAMPLER")
            .unwrap_or("parentbased_always_on")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "always_on" => OtelSampler::AlwaysOn,
            "always_off" => OtelSampler::AlwaysOff,
            "traceidratio" => OtelSampler::TraceIdRatio,
            "parentbased_always_on" => OtelSampler::ParentBasedAlwaysOn,
            "parentbased_always_off" => OtelSampler::ParentBasedAlwaysOff,
            "parentbased_traceidratio" => OtelSampler::ParentBasedTraceIdRatio,
            _ => return Err(ConfigError::Invalid("OTEL_TRACES_SAMPLER")),
        };
        let sampler_ratio = get("OTEL_TRACES_SAMPLER_ARG")
            .unwrap_or("1.0")
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|ratio| (0.0..=1.0).contains(ratio))
            .ok_or(ConfigError::Invalid("OTEL_TRACES_SAMPLER_ARG"))?;
        Ok(Self {
            endpoint,
            headers,
            service_name,
            resource_attributes,
            sampler,
            sampler_ratio,
        })
    }
}

fn endpoint(raw: &str, key: &'static str) -> Result<Url, ConfigError> {
    let bad = || ConfigError::Invalid(key);
    // Inspect the authority before URL normalization can discard empty userinfo.
    let (scheme, tail) = raw.split_once("://").ok_or_else(bad)?;
    let authority = tail.split('/').next().unwrap_or_default();
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || authority.is_empty()
        || authority.contains('@')
        || raw.contains(['\\', '?', '#'])
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(bad());
    }
    let url = Url::parse(raw).map_err(|_| bad())?;
    if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return Err(bad());
    }
    Ok(url)
}

fn pairs<'a>(
    raw: Option<&'a str>,
    key: &'static str,
) -> impl Iterator<Item = Result<(&'a str, String), ConfigError>> {
    raw.into_iter()
        .filter(|raw| !raw.trim().is_empty())
        .flat_map(move |raw| {
            raw.split(',').map(move |pair| {
                let (name, value) = pair.split_once('=').ok_or(ConfigError::Invalid(key))?;
                let name = name.trim();
                if name.is_empty() {
                    return Err(ConfigError::Invalid(key));
                }
                let value = percent_decode_str(value.trim())
                    .decode_utf8()
                    .map_err(|_| ConfigError::Invalid(key))?;
                Ok((name, value.into_owned()))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OxShelfConfig;

    fn configured<const N: usize>(settings: [(&str, &str); N]) -> Result<OxShelfConfig, ConfigError> {
        OxShelfConfig::from_pairs([("APP_ENV", "testing")].into_iter().chain(settings))
    }

    #[test]
    fn defaults_and_disabled_export() -> Result<(), ConfigError> {
        let config = configured([])?;
        assert!(config.otel().endpoint.is_none());
        assert_eq!(config.otel().service_name, "oxshelf");
        assert_eq!(config.otel().sampler, OtelSampler::ParentBasedAlwaysOn);
        assert_eq!(config.otel().sampler_ratio, 1.0);
        let from_resource = configured([
            ("APP_NAME", "App Wiki"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "service.name=wiki-prod,deployment.environment.name=prod",
            ),
        ])?;
        assert_eq!(from_resource.otel().service_name, "wiki-prod");
        let explicit_wins = configured([
            ("APP_NAME", "App Wiki"),
            ("OTEL_RESOURCE_ATTRIBUTES", "service.name=wiki-prod"),
            ("OTEL_SERVICE_NAME", "explicit-wiki"),
        ])?;
        assert_eq!(explicit_wins.otel().service_name, "explicit-wiki");
        for (key, value) in [("OTEL_SDK_DISABLED", "true"), ("OTEL_TRACES_EXPORTER", "NONE")] {
            let config = configured([
                ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
                ("APP_NAME", "My Wiki"),
                (key, value),
            ])?;
            assert!(config.otel().endpoint.is_none());
            assert_eq!(config.otel().service_name, "My Wiki");
        }
        Ok(())
    }

    #[test]
    fn endpoints_normalize_and_validate() -> Result<(), ConfigError> {
        let base = (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "HTTPS://collector.example:443/a%20b///",
        );
        let trace = ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "http://[::1]:4318/my-path");
        let config = configured([base])?;
        assert_eq!(
            config.otel().endpoint.as_ref().map(Url::as_str),
            Some("https://collector.example/a%20b/v1/traces")
        );
        let config = configured([base, trace])?;
        assert_eq!(config.otel().endpoint.as_ref().map(Url::as_str), Some(trace.1));
        for value in [
            "https://user:password@collector.example",
            "https://@collector.example",
            "ftp://collector.example",
            "https:/collector.example",
            "https:///collector.example",
            "http://collec\ttor.example",
            "http://collector.example/a b",
            "http://collector.example\\a",
            "http://collector.example/?key=x",
            "http://collector.example/#fragment",
        ] {
            for key in [base.0, trace.0] {
                assert!(
                    matches!(configured([(key, value)]), Err(ConfigError::Invalid(found)) if found == key)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn headers_merge_case_insensitively_and_debug_redacts() -> Result<(), ConfigError> {
        let config = configured([
            (
                "OTEL_EXPORTER_OTLP_HEADERS",
                "X-Api-Key=replace-me,x-team=operations%20team",
            ),
            ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "x-api-key=secret%2Cvalue"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "service.version=one,deployment.environment.name=staging",
            ),
            ("OTEL_SERVICE_NAME", "Wiki"),
        ])?;
        let otel = config.otel();
        let headers: BTreeMap<_, _> = otel.headers().collect();
        assert_eq!(headers.get("x-api-key"), Some(&"secret,value"));
        assert_eq!(headers.get("x-team"), Some(&"operations team"));
        assert_eq!(otel.resource_attributes["service.version"], "one");
        assert_eq!(otel.service_name, "Wiki");
        let debug = format!("{config:?} {otel:?}");
        assert!(debug.contains("[REDACTED]"));
        for secret in ["replace-me", "secret", "operations team"] {
            assert!(!debug.contains(secret));
        }
        assert!(config.get("OTEL_EXPORTER_OTLP_HEADERS").is_none());
        for value in ["missing-equals", "=unnamed", "x-test=%0Asecret"] {
            let key = "OTEL_EXPORTER_OTLP_TRACES_HEADERS";
            assert!(matches!(configured([(key, value)]), Err(ConfigError::Invalid(found)) if found == key));
        }
        Ok(())
    }

    #[test]
    fn sampler_and_ratio_are_validated() -> Result<(), ConfigError> {
        for sampler in [
            OtelSampler::AlwaysOn,
            OtelSampler::AlwaysOff,
            OtelSampler::TraceIdRatio,
            OtelSampler::ParentBasedAlwaysOn,
            OtelSampler::ParentBasedAlwaysOff,
            OtelSampler::ParentBasedTraceIdRatio,
        ] {
            let config = configured([
                ("OTEL_TRACES_SAMPLER", sampler.as_str()),
                ("OTEL_TRACES_SAMPLER_ARG", "0.125"),
            ])?;
            assert_eq!(config.otel().sampler, sampler);
            assert_eq!(config.otel().sampler_ratio, 0.125);
        }
        for (key, value) in [
            ("OTEL_TRACES_EXPORTER", "console"),
            ("OTEL_SDK_DISABLED", "maybe"),
            ("OTEL_TRACES_SAMPLER", "sometimes"),
            ("OTEL_TRACES_SAMPLER_ARG", "-0.1"),
            ("OTEL_TRACES_SAMPLER_ARG", "1.1"),
            ("OTEL_TRACES_SAMPLER_ARG", "NaN"),
            ("OTEL_TRACES_SAMPLER_ARG", "inf"),
        ] {
            assert!(matches!(configured([(key, value)]), Err(ConfigError::Invalid(found)) if found == key));
        }
        Ok(())
    }
}
