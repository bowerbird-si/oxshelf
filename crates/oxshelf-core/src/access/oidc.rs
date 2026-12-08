//! OpenID Connect client assembly, hardened HTTP transport, discovery validation,
//! claim extraction, and RP-initiated logout URL construction (`M5b`, ADR 0009 §5).

use std::{
    fs::File,
    io::Read,
    sync::{Arc, RwLock},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use laravel_rust_oidc_core::{
    HttpFuture, HttpMethod, HttpRequest, HttpResponse, HttpTransport, OidcClient, OidcClientConfig,
    OidcDiscovery, OidcError, OidcTokens, OidcUser, ReqwestTransport, SigningAlgorithm,
    TokenEndpointAuthMethod, TokenResponse, VerificationKey, discovery_url, extract_claim,
    validate_endpoint_url,
};
use serde_json::{Map, Value};
use subtle::ConstantTimeEq;
use url::{Url, form_urlencoded};

use crate::config::{OidcAlg, OidcConfig, OidcEndSessionEndpoint, OxShelfConfig};

/// Outbound HTTP timeout for every server-side OIDC request (ADR 0009 §5).
pub const OIDC_HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum response body size for discovery, token, and userinfo requests (64 KiB).
pub const OIDC_MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// Maximum response body size for JWKS documents (256 KiB).
pub const OIDC_MAX_JWKS_BYTES: usize = 256 * 1024;

/// Maximum age of an OIDC login `state` value in seconds (`OidcController.php:49`).
pub const OIDC_STATE_MAX_AGE_SECS: i64 = 180;

/// Discovery document cache TTL (15 minutes, matching BookStack).
pub const OIDC_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// Allowed clock skew for ID token `exp` and `iat` checks (±120 s, ADR 0009 §5).
pub const OIDC_CLOCK_SKEW: Duration = Duration::from_secs(120);

/// Cache key prefix used to store OIDC discovery documents in OxShelf's cache store.
pub fn oidc_discovery_cache_key(issuer: &str) -> String {
    format!("oidc-discovery::{issuer}")
}

/// Maps OxShelf's parsed [`OidcAlg`] allowlist entry onto `laravel-rust-oidc-core`'s [`SigningAlgorithm`].
pub const fn map_signing_alg(alg: OidcAlg) -> SigningAlgorithm {
    match alg {
        OidcAlg::Rs256 => SigningAlgorithm::Rs256,
        OidcAlg::Rs384 => SigningAlgorithm::Rs384,
        OidcAlg::Rs512 => SigningAlgorithm::Rs512,
        OidcAlg::Ps256 => SigningAlgorithm::Ps256,
        OidcAlg::Ps384 => SigningAlgorithm::Ps384,
        OidcAlg::Ps512 => SigningAlgorithm::Ps512,
        OidcAlg::Es256 => SigningAlgorithm::Es256,
        OidcAlg::Es384 => SigningAlgorithm::Es384,
    }
}

/// Computes the deduplicated scope list (`openid profile email` + `OIDC_ADDITIONAL_SCOPES`).
pub fn oidc_scopes(oidc: &OidcConfig) -> Vec<String> {
    let mut scopes = vec!["openid".to_owned(), "profile".to_owned(), "email".to_owned()];
    for extra in &oidc.additional_scopes {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && !scopes.iter().any(|existing| existing == trimmed) {
            scopes.push(trimmed.to_owned());
        }
    }
    scopes
}

/// Formats BookStack's session `oidc_state` value (`"<unix_time>:<state>"`).
pub fn format_oidc_state(now_unix: i64, state: &str) -> String {
    format!("{now_unix}:{state}")
}

/// Verifies a single-use session `oidc_state` (`"<unix_time>:<state>"`) in constant time
/// and enforces the 180-second lifetime window (`OidcController.php:44-53`).
pub fn verify_oidc_state(stored: Option<&str>, returned: Option<&str>, now_unix: i64) -> bool {
    let (Some(stored), Some(returned)) = (stored, returned) else {
        return false;
    };
    if returned.is_empty() {
        return false;
    }
    let Some((ts_str, expected_state)) = stored.split_once(':') else {
        return false;
    };
    if expected_state.is_empty() {
        return false;
    }
    let Ok(created_at) = ts_str.parse::<i64>() else {
        return false;
    };
    let oldest_allowed = now_unix.saturating_sub(OIDC_STATE_MAX_AGE_SECS);
    let newest_allowed = now_unix.saturating_add(5);
    if created_at < oldest_allowed || created_at > newest_allowed {
        return false;
    }
    expected_state.len() == returned.len() && bool::from(expected_state.as_bytes().ct_eq(returned.as_bytes()))
}

/// Loads a local `file://` public key (PEM or JWK) with a strict 64 KiB read cap.
pub fn load_static_public_key(public_key: &str) -> Result<VerificationKey, OidcError> {
    let path = public_key
        .trim()
        .strip_prefix("file://")
        .filter(|p| !p.is_empty() && !p.chars().any(char::is_control))
        .ok_or_else(|| OidcError::InvalidKey("OIDC_PUBLIC_KEY must use a file:// path".to_owned()))?;
    let file = File::open(path)
        .map_err(|err| OidcError::InvalidKey(format!("failed to open OIDC_PUBLIC_KEY file: {err}")))?;
    let mut raw = Vec::new();
    let cap = (OIDC_MAX_RESPONSE_BYTES as u64).saturating_add(1);
    file.take(cap)
        .read_to_end(&mut raw)
        .map_err(|err| OidcError::InvalidKey(format!("failed to read OIDC_PUBLIC_KEY file: {err}")))?;
    if raw.len() > OIDC_MAX_RESPONSE_BYTES {
        return Err(OidcError::InvalidKey(
            "OIDC_PUBLIC_KEY file exceeds maximum allowed size".to_owned(),
        ));
    }
    let text = String::from_utf8(raw)
        .map_err(|_| OidcError::InvalidKey("OIDC_PUBLIC_KEY file is not valid UTF-8".to_owned()))?;
    VerificationKey::from_pem_or_jwk(&text)
}

#[derive(Default)]
struct EndpointHints {
    jwks_uri: Option<Url>,
    userinfo_endpoint: Option<Url>,
}

/// Hardened OIDC HTTP transport enforcing HTTPS-only endpoints, 5 s timeout, no redirects,
/// strict JSON / `application/jwt` content types, and per-endpoint byte caps (64 KiB standard,
/// 256 KiB for JWKS).
///
/// Wraps either the production pure-Rust `reqwest`/`rustls` clients or an injected test
/// [`HttpTransport`] so integration tests execute the exact same policy checks without weakening
/// production defaults.
#[derive(Clone)]
pub struct OxShelfOidcTransport {
    backend: TransportBackend,
    hints: Arc<RwLock<EndpointHints>>,
}

#[derive(Clone)]
enum TransportBackend {
    Production {
        standard: ReqwestTransport,
        jwks: ReqwestTransport,
    },
    Custom(Arc<dyn HttpTransport>),
}

impl OxShelfOidcTransport {
    /// Builds the hardened production transport (HTTPS-only, 5 s timeout, no redirects,
    /// 64 KiB standard cap, 256 KiB JWKS cap).
    pub fn production() -> Result<Self, OidcError> {
        let standard = ReqwestTransport::with_limits(OIDC_HTTP_TIMEOUT, OIDC_MAX_RESPONSE_BYTES)?;
        let jwks = ReqwestTransport::with_limits(OIDC_HTTP_TIMEOUT, OIDC_MAX_JWKS_BYTES)?;
        Ok(Self {
            backend: TransportBackend::Production { standard, jwks },
            hints: Arc::new(RwLock::new(EndpointHints::default())),
        })
    }

    /// Wraps a custom [`HttpTransport`] (e.g. an in-process mock `axum` IdP) under all OxShelf
    /// policy checks (HTTPS URL enforcement, 5 s timeout, redirect refusal, Content-Type check,
    /// and 64 KiB / 256 KiB response caps).
    pub fn with_custom(inner: Arc<dyn HttpTransport>) -> Self {
        Self {
            backend: TransportBackend::Custom(inner),
            hints: Arc::new(RwLock::new(EndpointHints::default())),
        }
    }

    /// Records the resolved `jwks_uri` and `userinfo_endpoint` so the transport applies the
    /// 256 KiB JWKS size cap and `application/jwt` UserInfo media type accurately.
    pub fn set_endpoint_hints(&self, jwks_uri: Option<Url>, userinfo_endpoint: Option<Url>) {
        if let Ok(mut guard) = self.hints.write() {
            guard.jwks_uri = jwks_uri;
            guard.userinfo_endpoint = userinfo_endpoint;
        }
    }

    fn classify(&self, request: &HttpRequest) -> (bool, bool) {
        let guard = self.hints.read().ok();
        let is_jwks = guard
            .as_ref()
            .and_then(|h| h.jwks_uri.as_ref())
            .is_some_and(|uri| uri == &request.url);
        let accepts_jwt = guard
            .as_ref()
            .and_then(|h| h.userinfo_endpoint.as_ref())
            .is_some_and(|uri| uri == &request.url)
            || request.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("accept") && value.to_ascii_lowercase().contains("application/jwt")
            });
        (is_jwks, accepts_jwt)
    }
}

impl HttpTransport for OxShelfOidcTransport {
    fn send<'a>(&'a self, request: HttpRequest) -> HttpFuture<'a> {
        Box::pin(async move {
            // Production and test transports alike enforce HTTPS-only endpoint URLs.
            validate_endpoint_url(request.url.as_str(), false)?;
            let (is_jwks, accepts_jwt) = self.classify(&request);
            let max_bytes = if is_jwks {
                OIDC_MAX_JWKS_BYTES
            } else {
                OIDC_MAX_RESPONSE_BYTES
            };

            let send_fut = async {
                match &self.backend {
                    TransportBackend::Production { standard, jwks } => {
                        if is_jwks {
                            jwks.send(request).await
                        } else {
                            standard.send(request).await
                        }
                    }
                    TransportBackend::Custom(inner) => inner.send(request).await,
                }
            };

            let response: HttpResponse = tokio::time::timeout(OIDC_HTTP_TIMEOUT, send_fut)
                .await
                .map_err(|_| OidcError::Http("OIDC HTTP request timed out after 5 seconds".to_owned()))??;

            if (300..400).contains(&response.status) {
                return Err(OidcError::Http(format!(
                    "OIDC HTTP redirect refused (status {})",
                    response.status
                )));
            }

            if response.body.len() > max_bytes {
                return Err(OidcError::ResponseTooLarge { limit: max_bytes });
            }

            if (200..300).contains(&response.status) {
                let ct = response.content_type().unwrap_or_default();
                let valid_ct = is_json_content_type(&ct) || (accepts_jwt && ct == "application/jwt");
                if !valid_ct {
                    return Err(OidcError::Http(format!(
                        "unexpected OIDC response Content-Type `{ct}`"
                    )));
                }
            }

            Ok(response)
        })
    }
}

fn is_json_content_type(media_type: &str) -> bool {
    let Some((ty, subtype)) = media_type.split_once('/') else {
        return false;
    };
    if ty != "application" || subtype.contains('/') {
        return false;
    }
    if subtype == "json" {
        return true;
    }
    let Some(prefix) = subtype.strip_suffix("+json") else {
        return false;
    };
    !prefix.is_empty()
        && prefix.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Fetches and validates `.well-known/openid-configuration` through `transport`.
///
/// Enforces exact `issuer` equality and HTTPS-only endpoints (including `jwks_uri`).
pub async fn fetch_discovery_document(
    issuer: &str,
    transport: &OxShelfOidcTransport,
) -> Result<OidcDiscovery, OidcError> {
    let url = discovery_url(issuer, false)?;
    let request = HttpRequest {
        method: HttpMethod::Get,
        url,
        headers: vec![("Accept".to_owned(), "application/json".to_owned())],
        body: None,
    };
    let response = transport
        .send(request)
        .await
        .map_err(|err| OidcError::DiscoveryFailed(err.to_string()))?;
    if !(200..300).contains(&response.status) {
        return Err(OidcError::DiscoveryFailed(format!(
            "unexpected HTTP status {}",
            response.status
        )));
    }
    OidcDiscovery::parse_and_validate(&response.body, issuer, false)
}

/// Extracted OIDC user details following BookStack `OidcUserDetails.php`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OidcUserDetails {
    /// External authentication identifier (`OIDC_EXTERNAL_ID_CLAIM`, default `sub`).
    pub external_id: Option<String>,
    /// User email address (`email`).
    pub email: Option<String>,
    /// Joined display name (`OIDC_DISPLAY_NAME_CLAIMS`).
    pub name: Option<String>,
    /// Extracted string group names (`OIDC_GROUPS_CLAIM`, `None` when claim absent/non-array).
    pub groups: Option<Vec<String>>,
    /// Profile picture URL when a string starting with `http`.
    pub picture: Option<String>,
}

impl OidcUserDetails {
    /// Returns `true` when all required details (and groups when `group_sync_active`) are present.
    pub fn is_fully_populated(&self, group_sync_active: bool) -> bool {
        let missing = self.external_id.as_deref().is_none_or(str::is_empty)
            || self.email.as_deref().is_none_or(str::is_empty)
            || self.name.as_deref().is_none_or(str::is_empty)
            || (group_sync_active && self.groups.is_none());
        !missing
    }

    /// Populates or updates fields from a verified ID token or UserInfo claims map.
    pub fn populate_from_claims(&mut self, claims: &Map<String, Value>, config: &OidcConfig) {
        if let Some(ext) = claim_as_non_empty_string(claims, &config.external_id_claim) {
            self.external_id = Some(ext);
        }
        if let Some(email) = claim_as_non_empty_string(claims, "email") {
            self.email = Some(email);
        }
        let mut name_parts = Vec::new();
        for part in &config.display_name_claims {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(val) = claim_as_non_empty_string(claims, trimmed) {
                name_parts.push(val);
            }
        }
        if !name_parts.is_empty() {
            self.name = Some(name_parts.join(" "));
        }
        if !config.groups_claim.is_empty()
            && let Some(Value::Array(items)) = extract_claim(claims, &config.groups_claim)
        {
            let strings: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            self.groups = Some(strings);
        }
        if let Some(picture) = claims
            .get("picture")
            .and_then(Value::as_str)
            .filter(|s| s.starts_with("http"))
        {
            self.picture = Some(picture.to_owned());
        }
    }
}

fn claim_as_non_empty_string(claims: &Map<String, Value>, path: &str) -> Option<String> {
    match extract_claim(claims, path)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Returns the exact operator-configured `OIDC_ISSUER` string without URL trailing-slash
/// normalization so OIDC Discovery §4.3 and ID token `iss` checks match byte-for-byte.
pub fn configured_issuer(config: &OxShelfConfig) -> Option<&str> {
    let parsed = config.oidc().issuer.as_ref()?;
    config
        .get("OIDC_ISSUER")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or(Some(parsed.as_str()))
}

/// Builds a configured [`OidcClient`] from [`OxShelfConfig`], an optional cached [`OidcDiscovery`],
/// and a hardened [`OxShelfOidcTransport`].
pub fn build_oidc_client(
    config: &OxShelfConfig,
    transport: OxShelfOidcTransport,
    discovered: Option<&OidcDiscovery>,
) -> Result<OidcClient<OxShelfOidcTransport>, OidcError> {
    let oidc = config.oidc();
    let issuer = configured_issuer(config).map(str::to_owned).ok_or_else(|| {
        OidcError::Configuration("Missing required configuration \"issuer\" value".to_owned())
    })?;
    let client_id = oidc.client_id.clone().ok_or_else(|| {
        OidcError::Configuration("Missing required configuration \"clientId\" value".to_owned())
    })?;
    let client_secret = oidc
        .client_secret
        .as_ref()
        .map(|s| s.expose().to_owned())
        .ok_or_else(|| {
            OidcError::Configuration("Missing required configuration \"clientSecret\" value".to_owned())
        })?;
    let redirect_uri = config
        .url(&["oidc", "callback"])
        .map_err(|_| OidcError::Configuration("Invalid APP_URL for OIDC callback".to_owned()))?;

    let mut client_cfg = OidcClientConfig::new(issuer, client_id, client_secret, redirect_uri.as_str());
    client_cfg.scopes = oidc_scopes(oidc);
    client_cfg.allowed_algorithms = oidc.allowed_algs.iter().copied().map(map_signing_alg).collect();

    if let Some(pk_path) = oidc.public_key.as_deref() {
        client_cfg.static_keys = vec![load_static_public_key(pk_path)?];
    }

    client_cfg.authorization_endpoint = oidc
        .authorization_endpoint
        .as_ref()
        .map(|u| u.as_str().to_owned())
        .or_else(|| discovered.map(|d| d.authorization_endpoint.clone()));
    client_cfg.token_endpoint = oidc
        .token_endpoint
        .as_ref()
        .map(|u| u.as_str().to_owned())
        .or_else(|| discovered.map(|d| d.token_endpoint.clone()));
    client_cfg.userinfo_endpoint = oidc
        .userinfo_endpoint
        .as_ref()
        .map(|u| u.as_str().to_owned())
        .or_else(|| discovered.and_then(|d| d.userinfo_endpoint.clone()));
    client_cfg.jwks_uri = discovered.and_then(|d| d.jwks_uri.clone());
    client_cfg.end_session_endpoint = match &oidc.end_session_endpoint {
        OidcEndSessionEndpoint::Disabled => None,
        OidcEndSessionEndpoint::Url(url) => Some(url.as_str().to_owned()),
        OidcEndSessionEndpoint::Discover => discovered.and_then(|d| d.end_session_endpoint.clone()),
    };

    // Discovery is orchestrated through OxShelf's CacheStore (`oidc-discovery::<issuer>`), so
    // disable internal discovery when we already supplied the resolved document.
    client_cfg.discover = oidc.discover && discovered.is_none();
    client_cfg.uses_nonce = true;
    client_cfg.uses_pkce = true;
    client_cfg.require_email = false;
    client_cfg.fetch_userinfo_when_email_missing = false;
    client_cfg.always_fetch_userinfo = false;
    client_cfg.require_single_audience = true;
    client_cfg.require_iat = true;
    client_cfg.clock_skew = OIDC_CLOCK_SKEW;
    client_cfg.max_iat_age = Some(Duration::from_secs(86_400));
    client_cfg.max_token_bytes = OIDC_MAX_RESPONSE_BYTES;
    client_cfg.discovery_cache_ttl = OIDC_DISCOVERY_CACHE_TTL;
    client_cfg.token_auth_method = TokenEndpointAuthMethod::ClientSecretBasic;
    // Allow `redirect_uri` to be http://localhost in local dev if APP_URL is http, while
    // OxShelfOidcTransport ALWAYS enforces https:// on every outbound OIDC server request.
    // Validate every IdP endpoint explicitly with `allow_insecure_http = false` below.
    client_cfg.allow_insecure_http_for_testing = redirect_uri.scheme() == "http";

    validate_endpoint_url(&client_cfg.issuer, false)?;
    for endpoint in [
        client_cfg.authorization_endpoint.as_deref(),
        client_cfg.token_endpoint.as_deref(),
        client_cfg.userinfo_endpoint.as_deref(),
        client_cfg.jwks_uri.as_deref(),
        client_cfg.end_session_endpoint.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_endpoint_url(endpoint, false)?;
    }

    let jwks_hint = client_cfg
        .jwks_uri
        .as_deref()
        .map(|u| validate_endpoint_url(u, false))
        .transpose()?;
    let userinfo_hint = client_cfg
        .userinfo_endpoint
        .as_deref()
        .map(|u| validate_endpoint_url(u, false))
        .transpose()?;
    transport.set_endpoint_hints(jwks_hint, userinfo_hint);

    OidcClient::with_transport(client_cfg, transport)
}

/// Builds the `application/x-www-form-urlencoded` token-exchange request with HTTP Basic client
/// authentication synchronously so `form_urlencoded::Serializer` is never held across an `.await`.
fn build_token_exchange_request(
    token_endpoint: Url,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
) -> HttpRequest {
    let mut form = form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "authorization_code");
    form.append_pair("code", code);
    form.append_pair("redirect_uri", redirect_uri);
    form.append_pair("code_verifier", code_verifier);
    let body = form.finish().into_bytes();

    // RFC 6749 §2.3.1: URL-encode client_id and client_secret before Base64 encoding.
    let encoded_id: String = form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
    let encoded_secret: String = form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
    let basic = format!(
        "Basic {}",
        STANDARD.encode(format!("{encoded_id}:{encoded_secret}"))
    );

    HttpRequest {
        method: HttpMethod::Post,
        url: token_endpoint,
        headers: vec![
            ("Accept".to_owned(), "application/json".to_owned()),
            (
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            ),
            ("Authorization".to_owned(), basic),
        ],
        body: Some(body),
    }
}

/// Exchanges an OIDC authorization code at the provider's token endpoint with HTTP Basic client
/// authentication and PKCE `code_verifier`, then cryptographically verifies the returned ID token
/// (signature, pinned algorithm, `iss`, single-element `aud`, `azp`, `exp`/`iat` ±120 s, `sub`,
/// `nonce`, and `at_hash` when present) using [`OidcClient::verify_id_token`].
pub async fn exchange_oidc_code(
    client: &OidcClient<OxShelfOidcTransport>,
    transport: &OxShelfOidcTransport,
    code: &str,
    code_verifier: &str,
    expected_nonce: &str,
) -> Result<OidcUser, OidcError> {
    if code.trim().is_empty() {
        return Err(OidcError::InvalidCode(
            "authorization code must not be empty".to_owned(),
        ));
    }
    if code_verifier.is_empty() {
        return Err(OidcError::InvalidState);
    }
    if expected_nonce.is_empty() {
        return Err(OidcError::InvalidNonce);
    }

    let cfg = client.config();
    let token_endpoint_raw = cfg.token_endpoint.as_deref().ok_or_else(|| {
        OidcError::Configuration("Missing required configuration \"tokenEndpoint\" value".to_owned())
    })?;
    let token_endpoint = validate_endpoint_url(token_endpoint_raw, false)?;
    let request = build_token_exchange_request(
        token_endpoint,
        &cfg.client_id,
        &cfg.client_secret,
        &cfg.redirect_uri,
        code,
        code_verifier,
    );

    let response = transport.send(request).await?;
    if !(200..300).contains(&response.status) {
        return Err(OidcError::InvalidCode(format!(
            "token endpoint returned HTTP status {}",
            response.status
        )));
    }

    let token_response: TokenResponse = serde_json::from_slice(&response.body)
        .map_err(|err| OidcError::InvalidToken(format!("invalid token response JSON: {err}")))?;
    if token_response.access_token.is_empty() {
        return Err(OidcError::InvalidToken(
            "token response contained empty `access_token`".to_owned(),
        ));
    }
    match token_response.token_type.as_deref() {
        Some(tt) if tt.eq_ignore_ascii_case("bearer") => {}
        Some(other) => {
            return Err(OidcError::InvalidToken(format!(
                "unsupported token_type `{other}`; expected `Bearer`"
            )));
        }
        None => {
            return Err(OidcError::InvalidToken(
                "token response missing required `token_type`".to_owned(),
            ));
        }
    }

    let id_token_raw = token_response
        .id_token
        .as_deref()
        .ok_or_else(|| OidcError::InvalidToken("token response did not include an `id_token`".to_owned()))?;
    let verified = client
        .verify_id_token(
            id_token_raw,
            Some(expected_nonce),
            Some(&token_response.access_token),
        )
        .await?;

    let tokens = OidcTokens {
        access_token: Some(token_response.access_token.clone()),
        refresh_token: token_response.refresh_token.clone(),
        id_token: Some(id_token_raw.to_owned()),
        expires_in: token_response.expires_in,
    };

    OidcUser::from_claims(verified.claims.raw, tokens)
}

/// Builds the RP-initiated logout redirect URL preserving any existing query string on `endpoint`.
pub fn build_oidc_end_session_url(
    endpoint: &str,
    id_token_hint: Option<&str>,
    post_logout_redirect_uri: &Url,
) -> Result<Url, OidcError> {
    let mut url = validate_endpoint_url(endpoint, false)?;
    for (key, _) in url.query_pairs() {
        if matches!(key.as_ref(), "id_token_hint" | "post_logout_redirect_uri") {
            return Err(OidcError::Configuration(format!(
                "end_session_endpoint query already contains reserved parameter `{key}`"
            )));
        }
    }
    {
        let mut query = url.query_pairs_mut();
        if let Some(hint) = id_token_hint
            && !hint.is_empty()
        {
            query.append_pair("id_token_hint", hint);
        }
        query.append_pair("post_logout_redirect_uri", post_logout_redirect_uri.as_str());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oidc_state_verification_enforces_exact_match_and_180s_window() {
        let state = format_oidc_state(1_700_000_000, "secret-state-token");
        assert!(verify_oidc_state(
            Some(&state),
            Some("secret-state-token"),
            1_700_000_000
        ));
        assert!(verify_oidc_state(
            Some(&state),
            Some("secret-state-token"),
            1_700_000_180
        ));
        assert!(!verify_oidc_state(
            Some(&state),
            Some("secret-state-token"),
            1_700_000_181
        ));
        assert!(!verify_oidc_state(
            Some(&state),
            Some("wrong-state-token"),
            1_700_000_010
        ));
        assert!(!verify_oidc_state(
            None,
            Some("secret-state-token"),
            1_700_000_000
        ));
        assert!(!verify_oidc_state(
            Some("malformed"),
            Some("malformed"),
            1_700_000_000
        ));
    }

    #[test]
    fn oidc_scopes_deduplicate_preserving_bookstack_order() -> Result<(), crate::config::ConfigError> {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OIDC_ADDITIONAL_SCOPES", "groups, email, offline_access, groups"),
        ])?;
        assert_eq!(
            oidc_scopes(cfg.oidc()),
            vec!["openid", "profile", "email", "groups", "offline_access"]
        );
        Ok(())
    }

    #[test]
    fn oidc_user_details_extracts_nested_groups_display_name_and_picture()
    -> Result<(), crate::config::ConfigError> {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OIDC_DISPLAY_NAME_CLAIMS", "given_name|family_name"),
            ("OIDC_GROUPS_CLAIM", "realm_access.roles"),
            ("OIDC_USER_TO_GROUPS", "true"),
        ])?;
        let claims = json!({
            "sub": "user-42",
            "email": "ada@example.test",
            "given_name": "Ada",
            "family_name": "Lovelace",
            "realm_access": {
                "roles": ["admin", 123, null, {"nested": true}, "editors"]
            },
            "picture": "https://cdn.example.test/ada.png"
        });
        let map = claims.as_object().cloned().unwrap_or_default();
        let mut details = OidcUserDetails::default();
        details.populate_from_claims(&map, cfg.oidc());
        assert!(details.is_fully_populated(true));
        assert_eq!(details.external_id.as_deref(), Some("user-42"));
        assert_eq!(details.email.as_deref(), Some("ada@example.test"));
        assert_eq!(details.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(
            details.groups,
            Some(vec!["admin".to_owned(), "editors".to_owned()])
        );
        assert_eq!(
            details.picture.as_deref(),
            Some("https://cdn.example.test/ada.png")
        );

        // Non-http picture schemes (data:, javascript:, file:) are rejected.
        let bad_pic = json!({"sub": "u", "picture": "javascript:alert(1)"});
        let mut details2 = OidcUserDetails::default();
        details2.populate_from_claims(bad_pic.as_object().unwrap_or(&Map::new()), cfg.oidc());
        assert!(details2.picture.is_none());
        Ok(())
    }

    #[test]
    fn end_session_url_preserves_existing_query_joiner() -> Result<(), Box<dyn std::error::Error>> {
        let post_logout = Url::parse("https://wiki.example.test/kb/")?;
        let plain =
            build_oidc_end_session_url("https://idp.example.test/logout", Some("id-tok-1"), &post_logout)?;
        assert_eq!(
            plain.as_str(),
            "https://idp.example.test/logout?id_token_hint=id-tok-1&post_logout_redirect_uri=https%3A%2F%2Fwiki.example.test%2Fkb%2F"
        );

        let with_query = build_oidc_end_session_url(
            "https://idp.example.test/logout?client=bookstack",
            Some("id-tok-1"),
            &post_logout,
        )?;
        assert_eq!(
            with_query.as_str(),
            "https://idp.example.test/logout?client=bookstack&id_token_hint=id-tok-1&post_logout_redirect_uri=https%3A%2F%2Fwiki.example.test%2Fkb%2F"
        );
        Ok(())
    }

    #[test]
    fn configured_issuer_preserves_exact_trailing_slash_spelling() -> Result<(), crate::config::ConfigError> {
        let bare = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OIDC_ISSUER", "https://idp.example.test"),
        ])?;
        assert_eq!(configured_issuer(&bare), Some("https://idp.example.test"));

        let slashed = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OIDC_ISSUER", "https://idp.example.test/"),
        ])?;
        assert_eq!(configured_issuer(&slashed), Some("https://idp.example.test/"));
        Ok(())
    }
}
