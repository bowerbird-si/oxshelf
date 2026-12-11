//! Constrained, DNS-pinned server-side webhook requests.

use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant, SystemTime},
};

use regex::Regex;
use reqwest::{
    Client, Method, StatusCode,
    header::{self, HeaderName, HeaderValue},
};
use url::{Host, Url};

use crate::config::OxShelfConfig;

/// A server-side request failure, with no endpoint or response contents in its display text.
#[derive(Debug, thiserror::Error)]
pub enum SsrError {
    /// The URL is not usable as an HTTP destination.
    #[error("Invalid HTTP destination")]
    Url,
    /// No configured pattern matches the destination.
    #[error("Destination does not match allowed server-side request hosts")]
    Pattern,
    /// The destination resolved to a non-public address without explicit opt-in.
    #[error("Destination resolved to a blocked IP address")]
    Address,
    /// DNS did not yield any usable addresses.
    #[error("Destination name resolution failed")]
    Dns,
    /// A redirect was malformed or exceeded the hop limit.
    #[error("Invalid or excessive webhook redirects")]
    Redirect,
    /// The HTTP exchange failed.
    #[error("Webhook HTTP request failed")]
    Request,
    /// The total timeout expired.
    #[error("Webhook request timed out")]
    Timeout,
    /// The endpoint returned an error status.
    #[error("Response status from endpoint was {0}")]
    Status(u16),
    /// The response body exceeded the allowed byte limit.
    #[error("Response exceeded allowed byte size limit")]
    TooLarge,
}

/// Result of a single outbound webhook HTTP delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookHttpOutcome {
    /// Final HTTP status code returned by the endpoint.
    pub status_code: u16,
    /// Parsed `Retry-After` delay in seconds, if supplied by the endpoint.
    pub retry_after_secs: Option<u64>,
    /// Bounded, sanitized response excerpt when explicitly enabled for the webhook.
    pub response_excerpt: Option<String>,
    /// End-to-end delivery duration in milliseconds.
    pub duration_ms: u32,
}

/// Failure details from an outbound webhook HTTP delivery attempt.
#[derive(Debug)]
pub struct WebhookTransportError {
    /// Underlying server-side request failure category.
    pub error: SsrError,
    /// HTTP status code if an error response was received.
    pub status_code: Option<u16>,
    /// Parsed `Retry-After` delay in seconds, if supplied on the error response.
    pub retry_after_secs: Option<u64>,
    /// Bounded, sanitized response excerpt when explicitly enabled for the webhook.
    pub response_excerpt: Option<String>,
    /// End-to-end delivery duration in milliseconds.
    pub duration_ms: u32,
}

impl WebhookTransportError {
    fn from_error(error: SsrError, started: Instant) -> Self {
        Self {
            error,
            status_code: None,
            retry_after_secs: None,
            response_excerpt: None,
            duration_ms: elapsed_ms(started),
        }
    }
}

/// Sanitizes and truncates an HTTP response body excerpt for bounded delivery storage.
///
/// ```
/// use oxshelf_core::ssr::sanitize_response_excerpt;
/// assert_eq!(sanitize_response_excerpt(b"ok\r\nline2\x00!", 64), "ok line2 !");
/// ```
pub fn sanitize_response_excerpt(bytes: &[u8], max_chars: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut prev_space = true;
    for ch in text.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().to_owned()
}

/// Validates webhook destinations and pins the resulting DNS answers for delivery.
///
/// ```
/// use oxshelf_core::ssr::SsrUrlValidator;
/// let validator = SsrUrlValidator::new("https://*.example.com", false);
/// # let _ = validator;
/// ```
pub struct SsrUrlValidator {
    patterns: Vec<(Regex, Option<String>)>,
    allow_internal: bool,
}

impl SsrUrlValidator {
    /// Compiles BookStack URL-prefix rules and sets the explicit internal-network opt-in.
    pub fn new(patterns: &str, allow_internal: bool) -> Self {
        let patterns = patterns
            .split_ascii_whitespace()
            .map(|pattern| pattern.trim_end_matches('/'))
            .filter(|pattern| !pattern.is_empty())
            .filter_map(|pattern| {
                let (pattern, literal) = if let Some((scheme, rest)) = pattern.split_once("://") {
                    let end = rest.find('/').unwrap_or(rest.len());
                    let (authority, path) = rest.split_at(end);
                    let host_end = if authority.starts_with('[') {
                        authority.find(']').map_or(authority.len(), |at| at + 1)
                    } else {
                        authority.find(':').unwrap_or(authority.len())
                    };
                    let (host, port) = authority.split_at(host_end);
                    let literal = if scheme.contains('*') || host.contains(['*', '@', '?', '#', '\\', '%']) {
                        None
                    } else {
                        Url::parse(&format!("{scheme}://{host}"))
                            .ok()
                            .and_then(|url| url.host_str().map(str::to_owned))
                    };
                    // The URL parser canonicalizes explicit default ports away.
                    let default_port = (scheme.eq_ignore_ascii_case("http") && port == ":80")
                        || (scheme.eq_ignore_ascii_case("https") && port == ":443");
                    let pattern = if default_port {
                        format!("{scheme}://{host}{path}")
                    } else {
                        pattern.to_owned()
                    };
                    (pattern, literal)
                } else {
                    (pattern.to_owned(), None)
                };
                let body = regex::escape(&pattern).replace(r"\*", "[^/]*");
                let regex = Regex::new(&format!(r"(?i)\A{body}(?:/.*)?\z")).ok()?;
                Some((regex, literal))
            })
            .collect();
        Self {
            patterns,
            allow_internal,
        }
    }

    /// Uses the app's allowed-host and internal-address policy.
    pub fn from_config(config: &OxShelfConfig) -> Self {
        Self::new(config.allowed_ssr_hosts(), config.allow_internal_ssr())
    }

    /// Returns `true` when `ip` is a globally routable public IP address outside private,
    /// loopback, link-local, CGNAT, documentation, multicast, and IPv4-mapped IPv6 ranges.
    ///
    /// ```
    /// use std::net::IpAddr;
    /// use oxshelf_core::ssr::SsrUrlValidator;
    /// assert!(!SsrUrlValidator::is_public_ip("127.0.0.1".parse::<IpAddr>()?));
    /// assert!(SsrUrlValidator::is_public_ip("93.184.216.34".parse::<IpAddr>()?));
    /// # Ok::<(), std::net::AddrParseError>(())
    /// ```
    pub fn is_public_ip(ip: IpAddr) -> bool {
        is_public(ip)
    }

    /// Validates URL syntax, scheme, port, and configured host patterns without performing DNS.
    ///
    /// Returns the parsed URL and a flag indicating whether an explicit non-wildcard host rule
    /// matched the URL's host.
    pub fn validate_url_pattern(&self, input: &str, https_only: bool) -> Result<(Url, bool), SsrError> {
        let url = Url::parse(input.trim()).map_err(|_| SsrError::Url)?;
        let _ = url.host().ok_or(SsrError::Url)?;
        let scheme_ok = if https_only {
            url.scheme() == "https"
        } else {
            matches!(url.scheme(), "http" | "https")
        };
        if !scheme_ok {
            return Err(SsrError::Url);
        }
        let _ = url.port_or_known_default().ok_or(SsrError::Url)?;
        let mut matched_url = url.clone();
        let _ = matched_url.set_password(None);
        let _ = matched_url.set_username("");
        matched_url.set_query(None);
        matched_url.set_fragment(None);
        let mut allowed = false;
        let mut explicit = false;
        for (regex, literal) in &self.patterns {
            if regex.is_match(matched_url.as_str()) {
                allowed = true;
                explicit |= literal.as_deref() == url.host_str();
            }
        }
        if !allowed {
            return Err(SsrError::Pattern);
        }
        Ok((url, explicit))
    }

    /// Validates URL syntax, configured host patterns, and a caller-supplied list of resolved IP
    /// Validates a URL and a supplied set of resolved IP addresses without performing
    /// network DNS queries, sharing the exact resolved-socket checks used by live requests.
    pub fn validate_url_with_ips(
        &self,
        input: &str,
        https_only: bool,
        resolved_ips: &[IpAddr],
    ) -> Result<(Url, Vec<SocketAddr>), SsrError> {
        let (url, explicit) = self.validate_url_pattern(input, https_only)?;
        let port = url.port_or_known_default().ok_or(SsrError::Url)?;
        let sockets = match url.host().ok_or(SsrError::Url)? {
            Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
            Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
            Host::Domain(_) => resolved_ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect(),
        };
        let sockets = self.check_resolved_addrs(explicit, sockets)?;
        Ok((url, sockets))
    }

    fn check_resolved_addrs(
        &self,
        explicit: bool,
        sockets: Vec<SocketAddr>,
    ) -> Result<Vec<SocketAddr>, SsrError> {
        if sockets.is_empty() {
            return Err(SsrError::Dns);
        }
        if !self.allow_internal && !explicit && sockets.iter().any(|socket| !is_public(socket.ip())) {
            return Err(SsrError::Address);
        }
        Ok(sockets)
    }

    /// Resolves a redirect `Location` header relative to `current`, enforcing HTTPS-only rules
    /// and stripping credentials when crossing origins.
    pub fn resolve_redirect(current: &Url, location: &str, https_only: bool) -> Result<Url, SsrError> {
        resolve_redirect_url(current, location, https_only)
    }

    /// Resolves once and returns the canonical URL and the exact vetted sockets.
    pub async fn validate(&self, input: &str) -> Result<(Url, Vec<SocketAddr>), SsrError> {
        self.validate_with_scheme(input, false).await
    }

    /// Resolves once, requiring strictly the `https` scheme, and returns the canonical URL and
    /// the exact vetted sockets.
    pub async fn validate_https(&self, input: &str) -> Result<(Url, Vec<SocketAddr>), SsrError> {
        self.validate_with_scheme(input, true).await
    }

    async fn validate_with_scheme(
        &self,
        input: &str,
        https_only: bool,
    ) -> Result<(Url, Vec<SocketAddr>), SsrError> {
        let (url, explicit) = self.validate_url_pattern(input, https_only)?;
        let host = url.host().ok_or(SsrError::Url)?;
        let port = url.port_or_known_default().ok_or(SsrError::Url)?;
        let sockets: Vec<_> = match host {
            Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
            Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
            Host::Domain(host) => {
                tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host, port)))
                    .await
                    .map_err(|_| SsrError::Dns)?
                    .map_err(|_| SsrError::Dns)?
                    .collect()
            }
        };
        let sockets = self.check_resolved_addrs(explicit, sockets)?;
        Ok((url, sockets))
    }

    /// Posts JSON without proxies, revalidating and pinning each redirect destination.
    ///
    /// The timeout bounds the entire exchange, including DNS and response discard.
    pub async fn post_json(&self, endpoint: &str, json: Vec<u8>, seconds: u32) -> Result<(), SsrError> {
        self.post_json_webhook(endpoint, json, &[], seconds, true, false)
            .await
            .map(|_| ())
            .map_err(|failure| failure.error)
    }

    /// Posts exact JSON bytes for a webhook delivery without proxies, DNS-pinning every hop.
    ///
    /// When `allow_cross_origin_redirects` is `false` (used for signed deliveries), cross-origin
    /// redirects and method-changing `301`/`302`/`303` redirects are rejected before connecting to
    /// the redirect target so `X-OxShelf-Signature` is never leaked to another origin. When
    /// `capture_excerpt` is `false`, no response body bytes are read or stored.
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxshelf_core::ssr::SsrUrlValidator;
    /// let validator = SsrUrlValidator::new("https://hooks.example.test", false);
    /// let outcome = validator
    ///     .post_json_webhook(
    ///         "https://hooks.example.test/events",
    ///         br#"{"event":"page_update"}"#.to_vec(),
    ///         &[("X-OxShelf-Delivery", "01J00000000000000000000000")],
    ///         10,
    ///         false,
    ///         false,
    ///     )
    ///     .await
    ///     .map_err(|err| err.error)?;
    /// assert!(outcome.status_code < 400);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn post_json_webhook(
        &self,
        endpoint: &str,
        json: Vec<u8>,
        extra_headers: &[(&str, &str)],
        seconds: u32,
        allow_cross_origin_redirects: bool,
        capture_excerpt: bool,
    ) -> Result<WebhookHttpOutcome, WebhookTransportError> {
        const MAX_EXCERPT_RAW_BYTES: usize = 2048;
        const MAX_EXCERPT_CHARS: usize = 512;

        let started = Instant::now();
        let mut parsed_headers = Vec::with_capacity(extra_headers.len());
        for (name, value) in extra_headers {
            let header_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| WebhookTransportError::from_error(SsrError::Request, started))?;
            let header_value = HeaderValue::from_str(value)
                .map_err(|_| WebhookTransportError::from_error(SsrError::Request, started))?;
            parsed_headers.push((header_name, header_value));
        }

        let total_timeout = Duration::from_secs(u64::from(seconds.clamp(1, 600)));
        let head_exchange =
            tokio::time::timeout(total_timeout, async {
                let mut location = endpoint.to_owned();
                let mut method = Method::POST;
                let mut initial_origin = None;
                for hop in 0..=5 {
                    let (url, sockets) = self
                        .validate(&location)
                        .await
                        .map_err(|err| WebhookTransportError::from_error(err, started))?;
                    let origin = url.origin();
                    let expected_origin = initial_origin.get_or_insert_with(|| origin.clone());
                    if !allow_cross_origin_redirects && origin != *expected_origin {
                        return Err(WebhookTransportError::from_error(SsrError::Redirect, started));
                    }
                    let mut builder = Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .no_proxy()
                        .connect_timeout(Duration::from_secs(10));
                    if let Some(Host::Domain(host)) = url.host() {
                        builder = builder.resolve_to_addrs(host, &sockets);
                    }
                    let client = builder
                        .build()
                        .map_err(|_| WebhookTransportError::from_error(SsrError::Request, started))?;
                    let mut request = client.request(method.clone(), url.clone());
                    for (name, value) in &parsed_headers {
                        request = request.header(name.clone(), value.clone());
                    }
                    if method == Method::POST {
                        request = request
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(json.clone());
                    }
                    let response = request
                        .send()
                        .await
                        .map_err(|_| WebhookTransportError::from_error(SsrError::Request, started))?;
                    let status = response.status();
                    if is_redirect_status(status) {
                        let Some(next) = response.headers().get(header::LOCATION) else {
                            if !allow_cross_origin_redirects {
                                return Err(WebhookTransportError::from_error(SsrError::Redirect, started));
                            }
                            return Ok((status, None, None));
                        };
                        if hop == 5 {
                            return Err(WebhookTransportError::from_error(SsrError::Redirect, started));
                        }
                        if !allow_cross_origin_redirects
                            && !matches!(
                                status,
                                StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
                            )
                        {
                            return Err(WebhookTransportError::from_error(SsrError::Redirect, started));
                        }
                        let mut next = url
                            .join(next.to_str().map_err(|_| {
                                WebhookTransportError::from_error(SsrError::Redirect, started)
                            })?)
                            .map_err(|_| WebhookTransportError::from_error(SsrError::Redirect, started))?;
                        if next.origin() != *expected_origin {
                            if !allow_cross_origin_redirects {
                                return Err(WebhookTransportError::from_error(SsrError::Redirect, started));
                            }
                            let _ = next.set_password(None);
                            let _ = next.set_username("");
                        }
                        location = next.into();
                        if status == StatusCode::SEE_OTHER {
                            method = Method::GET;
                        }
                        continue;
                    }
                    let retry_after_secs = response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(parse_retry_after);
                    return Ok((status, retry_after_secs, Some(response)));
                }
                Err(WebhookTransportError::from_error(SsrError::Redirect, started))
            })
            .await;

        let (status, retry_after_secs, mut response) = match head_exchange {
            Ok(Ok(received)) => received,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(WebhookTransportError::from_error(SsrError::Timeout, started)),
        };

        // Once response headers have arrived, preserve the known HTTP status and treat optional
        // excerpt capture strictly as best effort so a stalled response body cannot turn a `200`
        // or terminal `4xx` into a retryable timeout.
        let response_excerpt = if capture_excerpt && let Some(resp) = response.as_mut() {
            let remaining_budget = total_timeout.saturating_sub(started.elapsed());
            let excerpt_budget = remaining_budget
                .min(Duration::from_secs(2))
                .max(Duration::from_millis(250));
            let mut raw = Vec::new();
            let _ = tokio::time::timeout(excerpt_budget, async {
                while raw.len() < MAX_EXCERPT_RAW_BYTES {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            let remaining = MAX_EXCERPT_RAW_BYTES - raw.len();
                            raw.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            })
            .await;
            let sanitized = sanitize_response_excerpt(&raw, MAX_EXCERPT_CHARS);
            (!sanitized.is_empty()).then_some(sanitized)
        } else {
            None
        };
        drop(response);

        let duration_ms = elapsed_ms(started);
        if status.as_u16() >= 400 {
            return Err(WebhookTransportError {
                error: SsrError::Status(status.as_u16()),
                status_code: Some(status.as_u16()),
                retry_after_secs,
                response_excerpt,
                duration_ms,
            });
        }
        Ok(WebhookHttpOutcome {
            status_code: status.as_u16(),
            retry_after_secs,
            response_excerpt,
            duration_ms,
        })
    }

    /// Posts JSON without proxies or redirects, DNS-pinning the resolved sockets and bounding the
    /// response body size.
    ///
    /// Unlike BookStack's webhook host rules, `allow_private_ips` strictly controls whether
    /// loopback/private/link-local addresses are accepted even when the endpoint matches a literal
    /// host rule, and redirects are always refused so credentials never leave the configured origin.
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), oxshelf_core::ssr::SsrError> {
    /// use std::time::Duration;
    /// use oxshelf_core::ssr::SsrUrlValidator;
    /// let validator = SsrUrlValidator::new("https://api.example.test/v1/embeddings", false);
    /// let _bytes = validator.post_json_strict(
    ///     "https://api.example.test/v1/embeddings",
    ///     br#"{"model":"demo","input":["hello"]}"#.to_vec(),
    ///     &[],
    ///     4 * 1024 * 1024,
    ///     Duration::from_secs(15),
    ///     true,
    ///     false,
    /// ).await?;
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_arguments)]
    pub async fn post_json_strict(
        &self,
        endpoint: &str,
        json: Vec<u8>,
        headers: &[(&str, &str)],
        max_response_bytes: u64,
        timeout: Duration,
        https_only: bool,
        allow_private_ips: bool,
    ) -> Result<Vec<u8>, SsrError> {
        let connect_timeout = timeout.min(Duration::from_secs(10));
        tokio::time::timeout(timeout, async {
            let (url, _) = self.validate_url_pattern(endpoint, https_only)?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err(SsrError::Url);
            }
            let host = url.host().ok_or(SsrError::Url)?;
            let port = url.port_or_known_default().ok_or(SsrError::Url)?;
            let sockets: Vec<_> = match host {
                Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
                Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
                Host::Domain(host) => {
                    tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host, port)))
                        .await
                        .map_err(|_| SsrError::Dns)?
                        .map_err(|_| SsrError::Dns)?
                        .collect()
                }
            };
            if sockets.is_empty() {
                return Err(SsrError::Dns);
            }
            if !allow_private_ips && sockets.iter().any(|socket| !is_public(socket.ip())) {
                return Err(SsrError::Address);
            }
            let mut builder = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(connect_timeout);
            if let Some(Host::Domain(host)) = url.host() {
                builder = builder.resolve_to_addrs(host, &sockets);
            }
            let client = builder.build().map_err(|_| SsrError::Request)?;
            let mut request = client
                .post(url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(json);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let mut response = request.send().await.map_err(|_| SsrError::Request)?;
            let status = response.status();
            if is_redirect_status(status) {
                return Err(SsrError::Redirect);
            }
            if !status.is_success() {
                return Err(SsrError::Status(status.as_u16()));
            }
            if response
                .content_length()
                .is_some_and(|len| len > max_response_bytes)
            {
                return Err(SsrError::TooLarge);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| SsrError::Request)? {
                if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_response_bytes {
                    return Err(SsrError::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| SsrError::Timeout)?
    }

    /// Fetches bounded response bytes via GET without proxies, revalidating and DNS-pinning every
    /// redirect hop up to `max_redirects`.
    pub async fn get_bytes(
        &self,
        endpoint: &str,
        max_bytes: u64,
        timeout: Duration,
        max_redirects: u8,
    ) -> Result<Vec<u8>, SsrError> {
        self.get_bytes_inner(endpoint, max_bytes, timeout, max_redirects, false)
            .await
    }

    /// Fetches bounded response bytes via GET requiring `https://` on the initial URL AND every
    /// redirect hop before issuing any network request, with per-hop DNS pinning.
    pub async fn get_bytes_https_only(
        &self,
        endpoint: &str,
        max_bytes: u64,
        timeout: Duration,
        max_redirects: u8,
    ) -> Result<Vec<u8>, SsrError> {
        self.get_bytes_inner(endpoint, max_bytes, timeout, max_redirects, true)
            .await
    }

    async fn get_bytes_inner(
        &self,
        endpoint: &str,
        max_bytes: u64,
        timeout: Duration,
        max_redirects: u8,
        https_only: bool,
    ) -> Result<Vec<u8>, SsrError> {
        self.get_bytes_with_transport(
            endpoint,
            max_bytes,
            timeout,
            max_redirects,
            https_only,
            |url, sockets, connect_timeout| async move {
                let mut builder = Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .no_proxy()
                    .connect_timeout(connect_timeout);
                if let Some(Host::Domain(host)) = url.host() {
                    builder = builder.resolve_to_addrs(host, &sockets);
                }
                let client = builder.build().map_err(|_| SsrError::Request)?;
                let mut response = client.get(url).send().await.map_err(|_| SsrError::Request)?;
                let status = response.status();
                if is_redirect_status(status)
                    && let Some(next) = response.headers().get(header::LOCATION)
                {
                    let location = next.to_str().map_err(|_| SsrError::Redirect)?.to_owned();
                    return Ok(HopOutcome::Redirect(location));
                }
                if !status.is_success() {
                    return Err(SsrError::Status(status.as_u16()));
                }
                if response.content_length().is_some_and(|len| len > max_bytes) {
                    return Err(SsrError::TooLarge);
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|_| SsrError::Request)? {
                    if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
                        return Err(SsrError::TooLarge);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(HopOutcome::Body(bytes))
            },
        )
        .await
    }

    async fn get_bytes_with_transport<F, Fut>(
        &self,
        endpoint: &str,
        max_bytes: u64,
        timeout: Duration,
        max_redirects: u8,
        https_only: bool,
        mut send_hop: F,
    ) -> Result<Vec<u8>, SsrError>
    where
        F: FnMut(Url, Vec<SocketAddr>, Duration) -> Fut,
        Fut: std::future::Future<Output = Result<HopOutcome, SsrError>>,
    {
        let connect_timeout = timeout.min(Duration::from_secs(5));
        tokio::time::timeout(timeout, async {
            let mut location = endpoint.to_owned();
            for hop in 0..=max_redirects {
                let (url, sockets) = self.validate_with_scheme(&location, https_only).await?;
                match send_hop(url.clone(), sockets, connect_timeout).await? {
                    HopOutcome::Redirect(next_raw) => {
                        if hop == max_redirects {
                            return Err(SsrError::Redirect);
                        }
                        let next = resolve_redirect_url(&url, &next_raw, https_only)?;
                        location = next.into();
                    }
                    HopOutcome::Body(bytes) => {
                        if bytes.len() as u64 > max_bytes {
                            return Err(SsrError::TooLarge);
                        }
                        return Ok(bytes);
                    }
                }
            }
            Err(SsrError::Redirect)
        })
        .await
        .map_err(|_| SsrError::Timeout)?
    }
}

enum HopOutcome {
    Redirect(String),
    Body(Vec<u8>),
}

fn elapsed_ms(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
}

fn parse_retry_after(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(seconds);
    }
    let at = httpdate::parse_http_date(trimmed).ok()?;
    let now = SystemTime::now();
    Some(at.duration_since(now).map_or(0, |delta| delta.as_secs()))
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn resolve_redirect_url(current: &Url, location: &str, https_only: bool) -> Result<Url, SsrError> {
    let mut next = current.join(location).map_err(|_| SsrError::Redirect)?;
    if https_only && next.scheme() != "https" {
        return Err(SsrError::Redirect);
    }
    if current.origin() != next.origin() {
        let _ = next.set_password(None);
        let _ = next.set_username("");
    }
    Ok(next)
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(ip) => {
            // Only globally scoped unicast, minus documentation and transition ranges.
            // Rejects the entire ::ffff:0:0/96 IPv4-mapped block unconditionally (RFC 6890).
            let parts = ip.segments();
            matches!(parts[0], 0x2000..=0x3fff)
                && !matches!(
                    parts,
                    [0x2001, 0x0000..=0x01ff | 0x0db8, ..] | [0x2002, ..] | [0x3fff, 0x0000..=0x0fff, ..]
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::AddrParseError;

    #[test]
    fn public_address_boundaries() -> Result<(), AddrParseError> {
        for (first, last) in [
            ("0.0.0.0", "0.255.255.255"),
            ("10.0.0.0", "10.255.255.255"),
            ("100.64.0.0", "100.127.255.255"),
            ("127.0.0.0", "127.255.255.255"),
            ("169.254.0.0", "169.254.255.255"),
            ("172.16.0.0", "172.31.255.255"),
            ("192.0.0.0", "192.0.0.255"),
            ("192.0.2.0", "192.0.2.255"),
            ("192.88.99.0", "192.88.99.255"),
            ("192.168.0.0", "192.168.255.255"),
            ("198.18.0.0", "198.19.255.255"),
            ("198.51.100.0", "198.51.100.255"),
            ("203.0.113.0", "203.0.113.255"),
            ("224.0.0.0", "239.255.255.255"),
            ("240.0.0.0", "255.255.255.255"),
            ("::", "::ffff:ffff"),
            ("::ffff:0.0.0.0", "::ffff:255.255.255.255"),
            ("::ffff:0:0:0", "::ffff:0:ffff:ffff"),
            ("64:ff9b::", "64:ff9b::ffff:ffff"),
            ("64:ff9b:1::", "64:ff9b:1:ffff:ffff:ffff:ffff:ffff"),
            ("100::", "100::ffff:ffff:ffff:ffff"),
            ("2001::", "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2001::", "2001:0:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2001:2::", "2001:2:0:ffff:ffff:ffff:ffff:ffff"),
            ("2001:10::", "2001:1f:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2001:20::", "2001:2f:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2001:db8::", "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2002::", "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("3fff::", "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("fc00::", "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("fe80::", "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("fec0::", "feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("ff00::", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
        ] {
            for addr in [first, last] {
                assert!(!is_public(addr.parse()?), "{addr}");
            }
        }
        for addr in [
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.0",
            "198.20.0.0",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2001:200::",
            "2001:db9::",
            "2003::",
            "3fff:1000::",
        ] {
            assert!(is_public(addr.parse()?), "{addr}");
        }
        for addr in ["1fff:ffff::", "4000::", "::93.184.216.34", "::ffff:93.184.216.34"] {
            assert!(!is_public(addr.parse()?), "{addr}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn https_only_rejects_plaintext_initial_url_before_connecting()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_task = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            if let Ok((_stream, _)) = listener.accept().await {
                hits_task.fetch_add(1, Ordering::SeqCst);
            }
        });

        // Even with wildcard allowlist and internal SSR enabled, `get_bytes_https_only` MUST
        // reject an `http://` URL before making any TCP connection.
        let validator = SsrUrlValidator::new("*", true);
        let err = validator
            .get_bytes_https_only(
                &format!("http://127.0.0.1:{port}/metadata.xml"),
                1024 * 1024,
                Duration::from_secs(5),
                2,
            )
            .await
            .err()
            .ok_or("expected http:// URL to be rejected")?;
        assert!(
            matches!(err, SsrError::Url),
            "expected SsrError::Url, got {err:?}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "https_only must reject http:// before connecting"
        );
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn https_only_rejects_downgrade_redirect_to_http_before_following()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let validator = SsrUrlValidator::new("*", true);
        let hops = Arc::new(AtomicUsize::new(0));
        let hops_ref = Arc::clone(&hops);

        // Hop 0 is https://127.0.0.1:8443/metadata.xml returning 302 to http://127.0.0.1:8080/evil.xml.
        let err = validator
            .get_bytes_with_transport(
                "https://127.0.0.1:8443/metadata.xml",
                1024 * 1024,
                Duration::from_secs(5),
                2,
                true,
                move |url, _sockets, _timeout| {
                    let hops_inner = Arc::clone(&hops_ref);
                    async move {
                        let hop_no = hops_inner.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(
                            url.scheme(),
                            "https",
                            "transport must never be invoked for non-https"
                        );
                        if hop_no == 0 {
                            Ok(HopOutcome::Redirect("http://127.0.0.1:8080/evil.xml".to_owned()))
                        } else {
                            Ok(HopOutcome::Body(b"should never be reached".to_vec()))
                        }
                    }
                },
            )
            .await
            .err()
            .ok_or("expected https -> http redirect to fail")?;
        assert!(
            matches!(err, SsrError::Redirect),
            "expected SsrError::Redirect, got {err:?}"
        );
        assert_eq!(
            hops.load(Ordering::SeqCst),
            1,
            "downgrade redirect to http:// must be rejected before issuing hop 1"
        );

        // An https -> https redirect still succeeds cleanly through the same loop.
        let ok_hops = Arc::new(AtomicUsize::new(0));
        let ok_hops_ref = Arc::clone(&ok_hops);
        let body = validator
            .get_bytes_with_transport(
                "https://127.0.0.1:8443/metadata.xml",
                1024 * 1024,
                Duration::from_secs(5),
                2,
                true,
                move |_url, _sockets, _timeout| {
                    let hops_inner = Arc::clone(&ok_hops_ref);
                    async move {
                        if hops_inner.fetch_add(1, Ordering::SeqCst) == 0 {
                            Ok(HopOutcome::Redirect(
                                "https://127.0.0.1:8444/final-metadata.xml".to_owned(),
                            ))
                        } else {
                            Ok(HopOutcome::Body(b"<EntityDescriptor/>".to_vec()))
                        }
                    }
                },
            )
            .await?;
        assert_eq!(body, b"<EntityDescriptor/>");
        assert_eq!(ok_hops.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[test]
    fn shared_resolved_socket_check_rejects_empty_and_mixed_answers_and_retains_exact_sockets() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        let wildcard = SsrUrlValidator::new("*", false);
        let public_v4 = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
        let public_v6 = IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111));
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);

        assert!(matches!(
            wildcard.validate_url_with_ips("https://hooks.example.test/cb", true, &[]),
            Err(SsrError::Dns)
        ));
        assert!(matches!(
            wildcard.validate_url_with_ips("https://hooks.example.test/cb", true, &[public_v4, loopback]),
            Err(SsrError::Address)
        ));

        let Ok((url, sockets)) = wildcard.validate_url_with_ips(
            "https://hooks.example.test:8443/cb",
            true,
            &[public_v4, public_v6],
        ) else {
            panic!("expected valid public resolved sockets");
        };
        assert_eq!(url.as_str(), "https://hooks.example.test:8443/cb");
        assert_eq!(
            sockets,
            vec![SocketAddr::new(public_v4, 8443), SocketAddr::new(public_v6, 8443),]
        );
    }
}
