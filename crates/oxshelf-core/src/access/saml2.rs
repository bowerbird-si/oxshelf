//! SAML 2.0 Service Provider configuration assembly, encrypted ACS handoff envelope,
//! assertion replay-cache helpers, metadata autoloading via `SsrUrlValidator`, user detail
//! extraction, and Single Logout (`SLS`) helpers (`M5c`, ADR 0009 §8).

use std::{fmt, future::Future, pin::Pin, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use laravel_rust_saml2_core::{
    AC_PASSWORD_PROTECTED, BINDING_HTTP_REDIRECT, DEFAULT_MAX_PAYLOAD_BYTES, DigestAlgorithm, IdpConfig,
    IdpMetadata, IdpMetadataParseOptions, NAMEID_EMAIL_ADDRESS, RequestedAuthnContext, Saml2Client,
    Saml2ClientConfig, Saml2Error, SamlAssertion, SecurityConfig, SignatureAlgorithm, SigningKey, SpConfig,
    X509Certificate, build_sp_metadata, parse_idp_metadata_with_options, validate_relay_state,
};
use percent_encoding::percent_decode_str;
use rand::distr::{Alphanumeric, SampleString};
use serde_json::{Map, Value, json};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    access::mfa::{AppKeyEncrypter, MfaError},
    config::{AppKey, OxShelfConfig, Saml2AuthnContext, Saml2Config, Saml2RequestedAuthnContextOverride},
    ssr::{SsrError, SsrUrlValidator},
};

/// TTL for encrypted `SAMLResponse` entries stored during the `POST /saml2/acs` -> `GET /saml2/acs`
/// cookie-safe handoff (10 seconds, ADR 0009 §8).
pub const SAML2_ACS_CACHE_TTL: Duration = Duration::from_secs(10);

/// Cache TTL for autoloaded SAML2 IdP metadata documents (15 minutes).
pub const SAML2_METADATA_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// Maximum byte size accepted for autoloaded SAML2 IdP metadata XML (1 MiB, ADR 0009 §8).
pub const SAML2_METADATA_MAX_BYTES: usize = 1024 * 1024;

/// Outbound HTTP timeout for `SAML2_AUTOLOAD_METADATA` fetches (5 seconds, ADR 0009 §8).
pub const SAML2_METADATA_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum byte size accepted for a Base64-encoded `SAMLResponse` form parameter (256 KiB).
pub const SAML2_MAX_ACS_PAYLOAD_BYTES: usize = DEFAULT_MAX_PAYLOAD_BYTES;

/// Maximum number of concurrent unconsumed `saml2_acs:` handoff entries allowed in cache.
pub const SAML2_ACS_MAX_ENTRIES: usize = 1024;

/// Maximum cumulative byte size across all outstanding `saml2_acs:` handoff entries (16 MiB).
pub const SAML2_ACS_MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Length of the CSPRNG ACS handoff identifier (`[A-Za-z0-9]{16}`).
pub const SAML2_ACS_ID_LEN: usize = 16;

const SAML2_ACS_HKDF_INFO: &[u8] = b"oxshelf saml2_acs v1";

/// Boxed async future returned by [`Saml2MetadataFetcher`].
pub type Saml2MetadataFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, SsrError>> + Send + 'a>>;

/// Pluggable metadata fetcher for `SAML2_AUTOLOAD_METADATA` (code-level test injection only;
/// production always uses DNS-pinned HTTPS-only [`SsrUrlValidator::get_bytes_https_only`]).
pub trait Saml2MetadataFetcher: Send + Sync {
    /// Fetches raw IdP metadata XML bytes from `url`.
    fn fetch<'a>(&'a self, url: &'a str) -> Saml2MetadataFuture<'a>;
}

/// Generates a 16-character CSPRNG ACS handoff ID over `[A-Za-z0-9]`.
#[must_use]
pub fn generate_acs_id() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), SAML2_ACS_ID_LEN)
}

/// Validates that `id` is strictly 16 ASCII alphanumeric characters.
#[must_use]
pub fn is_valid_acs_id(id: &str) -> bool {
    id.len() == SAML2_ACS_ID_LEN && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Returns the cache key used for the `POST /saml2/acs` -> `GET /saml2/acs` handoff.
#[must_use]
pub fn saml2_acs_cache_key(acs_id: &str) -> String {
    format!("saml2_acs:{acs_id}")
}

/// Returns the atomic replay-cache key for a verified SAML2 assertion.
#[must_use]
pub fn saml2_replay_cache_key(issuer: &str, assertion_id: &str) -> String {
    format!("saml2_replay:{issuer}:{assertion_id}")
}

/// Returns the versioned cache key used to store autoloaded IdP metadata XML.
///
/// The `https-v2` namespace ensures upgrades retaining an existing file cache cannot reuse
/// metadata cached by pre-hardening builds that allowed HTTP redirects.
#[must_use]
pub fn saml2_metadata_cache_key(entity_id: &str) -> String {
    format!("saml2-metadata:https-v2::{entity_id}")
}

/// Computes the replay-cache retention TTL so the assertion ID stays cached at least until
/// `assertion.replay_cache_until` (never `not_on_or_after`, with a +1 s safety margin for
/// whole-second cache timestamps).
#[must_use]
pub fn replay_cache_ttl(replay_cache_until: i64, now_unix: i64) -> Duration {
    let remaining = replay_cache_until.saturating_sub(now_unix);
    let secs = u64::try_from(remaining).unwrap_or(0).saturating_add(1);
    Duration::from_secs(secs)
}

/// Encrypts a bounded `SAMLResponse` using `APP_KEY` AEAD bound to `acs_id` as AAD.
pub fn encrypt_acs_response(app_key: &AppKey, acs_id: &str, saml_response: &str) -> Result<String, MfaError> {
    if !is_valid_acs_id(acs_id) || saml_response.is_empty() {
        return Err(MfaError::InvalidEnvelope);
    }
    if saml_response.len() > SAML2_MAX_ACS_PAYLOAD_BYTES {
        return Err(MfaError::EnvelopeTooLarge);
    }
    AppKeyEncrypter::new(app_key).encrypt_aead(
        SAML2_ACS_HKDF_INFO,
        acs_id.as_bytes(),
        saml_response.as_bytes(),
    )
}

/// Decrypts a `SAMLResponse` produced by [`encrypt_acs_response`] using `acs_id` as AAD.
pub fn decrypt_acs_response(app_key: &AppKey, acs_id: &str, encrypted: &str) -> Result<String, MfaError> {
    if !is_valid_acs_id(acs_id) {
        return Err(MfaError::InvalidEnvelope);
    }
    // Base64url expansion (~4/3) + 28-byte AEAD overhead fits cleanly inside 2x payload cap.
    let max_encoded = SAML2_MAX_ACS_PAYLOAD_BYTES.saturating_mul(2);
    let plaintext = AppKeyEncrypter::new(app_key).decrypt_aead(
        SAML2_ACS_HKDF_INFO,
        acs_id.as_bytes(),
        encrypted,
        max_encoded,
    )?;
    if plaintext.is_empty() || plaintext.len() > SAML2_MAX_ACS_PAYLOAD_BYTES {
        return Err(MfaError::InvalidEnvelope);
    }
    String::from_utf8(plaintext.to_vec()).map_err(|_| MfaError::InvalidEnvelope)
}

/// Parses raw IdP metadata XML bytes under strict XXE/DTD/PI/size limits (1 MiB cap).
pub fn parse_idp_metadata_bytes(bytes: &[u8]) -> Result<IdpMetadata, Saml2Error> {
    if bytes.len() > SAML2_METADATA_MAX_BYTES {
        return Err(Saml2Error::PayloadTooLarge {
            limit: SAML2_METADATA_MAX_BYTES,
            actual: bytes.len(),
        });
    }
    let xml = std::str::from_utf8(bytes)
        .map_err(|_| Saml2Error::InvalidMetadata("IdP metadata XML is not valid UTF-8".to_owned()))?;
    let options = IdpMetadataParseOptions {
        max_bytes: SAML2_METADATA_MAX_BYTES,
        ..Default::default()
    };
    parse_idp_metadata_with_options(xml, &options)
}

/// Fetches raw SAML2 IdP metadata XML bytes via DNS-pinned HTTPS-only
/// [`SsrUrlValidator::get_bytes_https_only`] (1 MiB cap, 5 s timeout, at most 2 validated
/// `https://` redirects) or an injected test fetcher.
///
/// Always rejects non-`https://` initial URLs before any network or fetcher call.
pub async fn fetch_idp_metadata_bytes(
    url: &str,
    validator: &SsrUrlValidator,
    custom_fetcher: Option<&dyn Saml2MetadataFetcher>,
) -> Result<Vec<u8>, Saml2Error> {
    let parsed = Url::parse(url.trim())
        .map_err(|_| Saml2Error::InvalidMetadata("SAML2 metadata URL is invalid".to_owned()))?;
    if parsed.scheme() != "https" || parsed.host().is_none() {
        return Err(Saml2Error::InvalidMetadata(
            "SAML2_AUTOLOAD_METADATA requires an https:// URL".to_owned(),
        ));
    }
    let bytes = match custom_fetcher {
        Some(fetcher) => fetcher
            .fetch(url)
            .await
            .map_err(|err| Saml2Error::InvalidMetadata(format!("metadata fetch failed: {err}")))?,
        None => validator
            .get_bytes_https_only(url, SAML2_METADATA_MAX_BYTES as u64, SAML2_METADATA_TIMEOUT, 2)
            .await
            .map_err(|err| Saml2Error::InvalidMetadata(format!("metadata fetch failed: {err}")))?,
    };
    if bytes.len() > SAML2_METADATA_MAX_BYTES {
        return Err(Saml2Error::PayloadTooLarge {
            limit: SAML2_METADATA_MAX_BYTES,
            actual: bytes.len(),
        });
    }
    Ok(bytes)
}

/// Parses an SP private key from PEM (`PRIVATE KEY` / `RSA PRIVATE KEY`) or BookStack's
/// headerless single-line Base64 DER representation.
pub fn parse_sp_private_key(input: &str) -> Result<SigningKey, Saml2Error> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(Saml2Error::InvalidKey("SP private key is empty".to_owned()));
    }
    if trimmed.contains("-----BEGIN ") {
        return SigningKey::from_pem(trimmed);
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let der = Zeroizing::new(
        BASE64_STANDARD
            .decode(compact.as_bytes())
            .map_err(|_| Saml2Error::InvalidKey("invalid SP private key base64".to_owned()))?,
    );
    SigningKey::from_pkcs8_der(&der).or_else(|_| SigningKey::from_rsa_pkcs1_der(&der))
}

/// Builds a validated [`Saml2ClientConfig`] following BookStack's exact merge order:
/// 1. Base (`SAML2_*` env vars)
/// 2. Dynamic SP details (`<APP_URL>/saml2/metadata`, `/saml2/acs`, `/saml2/sls`)
/// 3. Autoloaded IdP metadata (when `!sp_only` and `metadata` is `Some`)
/// 4. Typed allowlist overrides (`SAML2_ONELOGIN_OVERRIDES`)
pub fn build_saml2_client_config(
    config: &OxShelfConfig,
    metadata: Option<&IdpMetadata>,
    sp_only: bool,
) -> Result<Saml2ClientConfig, Saml2Error> {
    let saml2 = config.saml2();
    let overrides = &saml2.overrides;

    // Layer 1 + Layer 2: Base SP settings merged with dynamic APP_URL endpoints.
    let sp_entity_id = config
        .url(&["saml2", "metadata"])
        .map_err(|_| Saml2Error::Configuration("invalid APP_URL for SP entityId".to_owned()))?
        .to_string();
    let sp_acs_url = config
        .url(&["saml2", "acs"])
        .map_err(|_| Saml2Error::Configuration("invalid APP_URL for SP ACS URL".to_owned()))?
        .to_string();
    let sp_sls_url = config
        .url(&["saml2", "sls"])
        .map_err(|_| Saml2Error::Configuration("invalid APP_URL for SP SLS URL".to_owned()))?
        .to_string();

    let mut sp = SpConfig::new(sp_entity_id, sp_acs_url);
    sp.sls_url = Some(sp_sls_url);
    sp.name_id_format = NAMEID_EMAIL_ADDRESS.to_owned();
    if let Some(ref raw_cert) = saml2.sp_x509 {
        sp.certificate = Some(X509Certificate::from_pem_or_base64(raw_cert)?);
    }
    if let Some(ref raw_key) = saml2.sp_x509_key {
        sp.private_key = Some(parse_sp_private_key(raw_key.expose())?);
    }

    // Layer 1: Base IdP settings.
    let mut idp_entity_id = saml2.idp_entity_id.clone().unwrap_or_default();
    let mut idp_sso_url = saml2
        .idp_sso
        .as_ref()
        .map(|u| u.as_str().to_owned())
        .unwrap_or_default();
    let mut idp_sso_binding = BINDING_HTTP_REDIRECT.to_owned();
    let mut idp_slo_url = saml2.idp_slo.as_ref().map(|u| u.as_str().to_owned());
    let mut idp_slo_response_url: Option<String> = None;
    let mut idp_slo_binding = BINDING_HTTP_REDIRECT.to_owned();
    let mut idp_certs: Vec<X509Certificate> = if !sp_only {
        match saml2.idp_x509.as_deref() {
            Some(raw) => vec![X509Certificate::from_pem_or_base64(raw)?],
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };

    // Layer 3: Autoloaded IdP metadata (only when not sp_only).
    if !sp_only && let Some(meta) = metadata {
        idp_entity_id.clone_from(&meta.entity_id);
        if let Some(ref sso) = meta.sso_service {
            idp_sso_url.clone_from(&sso.location);
            idp_sso_binding.clone_from(&sso.binding);
        }
        if let Some(ref slo) = meta.slo_service {
            idp_slo_url = Some(slo.location.clone());
            idp_slo_response_url.clone_from(&slo.response_location);
            idp_slo_binding.clone_from(&slo.binding);
        }
        if !meta.signing_certificates.is_empty() {
            idp_certs.clone_from(&meta.signing_certificates);
        }
    }

    // Layer 4: Typed allowlist overrides (`SAML2_ONELOGIN_OVERRIDES`).
    if let Some(ref sp_ov) = overrides.sp {
        if let Some(ref eid) = sp_ov.entity_id {
            sp.entity_id.clone_from(eid);
        }
        if let Some(ref fmt) = sp_ov.name_id_format {
            sp.name_id_format.clone_from(fmt);
        }
        if let Some(ref cert_raw) = sp_ov.x509cert {
            sp.certificate = Some(X509Certificate::from_pem_or_base64(cert_raw)?);
        }
        if let Some(ref key_raw) = sp_ov.private_key {
            sp.private_key = Some(parse_sp_private_key(key_raw.expose())?);
        }
    }

    if !sp_only && let Some(ref idp_ov) = overrides.idp {
        if let Some(ref eid) = idp_ov.entity_id {
            idp_entity_id.clone_from(eid);
        }
        if let Some(ref sso_ov) = idp_ov.single_sign_on_service {
            if let Some(ref url) = sso_ov.url {
                idp_sso_url.clone_from(url);
            }
            if let Some(ref binding) = sso_ov.binding {
                idp_sso_binding.clone_from(binding);
            }
        }
        if let Some(ref slo_ov) = idp_ov.single_logout_service {
            if let Some(ref url) = slo_ov.url {
                idp_slo_url = Some(url.clone());
            }
            if let Some(ref resp_url) = slo_ov.response_url {
                idp_slo_response_url = Some(resp_url.clone());
            }
            if let Some(ref binding) = slo_ov.binding {
                idp_slo_binding.clone_from(binding);
            }
        }
        if let Some(ref cert_raw) = idp_ov.x509cert {
            idp_certs = vec![X509Certificate::from_pem_or_base64(cert_raw)?];
        }
        if let Some(ref multi) = idp_ov.x509cert_multi
            && !multi.signing.is_empty()
        {
            idp_certs = multi
                .signing
                .iter()
                .map(|raw| X509Certificate::from_pem_or_base64(raw))
                .collect::<Result<Vec<_>, _>>()?;
        }
    }

    // Security policy assembly (fail closed).
    let mut security = SecurityConfig {
        authn_requests_signed: saml2.authn_requests_signed,
        logout_requests_signed: saml2.logout_request_signed,
        logout_responses_signed: saml2.logout_response_signed,
        // BookStack parity: accept genuine IdP-initiated responses (with NO InResponseTo),
        // while rejecting unsolicited responses that carry any stray InResponseTo.
        allow_unsolicited_responses: true,
        reject_unsolicited_responses_with_in_response_to: true,
        allow_insecure_http_endpoints: false,
        ..SecurityConfig::default()
    };

    if let Some(ref key) = sp.private_key {
        security.signature_algorithm = key.default_algorithm();
    }

    security.requested_authn_context = match &saml2.idp_authn_context {
        Saml2AuthnContext::Default => RequestedAuthnContext::Default,
        Saml2AuthnContext::Disabled => RequestedAuthnContext::Disabled,
        Saml2AuthnContext::Explicit(contexts) => RequestedAuthnContext::Exact(contexts.clone()),
    };

    if let Some(ref sec_ov) = overrides.security {
        if sec_ov.want_xml_validation == Some(false) {
            return Err(Saml2Error::Configuration(
                "`security.wantXMLValidation` cannot be disabled".to_owned(),
            ));
        }
        if sec_ov.want_assertions_encrypted == Some(true)
            || sec_ov.name_id_encrypted == Some(true)
            || sec_ov.want_name_id_encrypted == Some(true)
        {
            return Err(Saml2Error::Configuration(
                "SAML2 XML encryption (`wantAssertionsEncrypted`/`nameIdEncrypted`/`wantNameIdEncrypted`) is not supported"
                    .to_owned(),
            ));
        }
        if sec_ov.want_name_id == Some(false) {
            return Err(Saml2Error::Configuration(
                "`security.wantNameId` cannot be disabled".to_owned(),
            ));
        }
        if let Some(v) = sec_ov.authn_requests_signed {
            security.authn_requests_signed = v;
        }
        if let Some(v) = sec_ov.logout_request_signed {
            security.logout_requests_signed = v;
        }
        if let Some(v) = sec_ov.logout_response_signed {
            security.logout_responses_signed = v;
        }
        if let Some(v) = sec_ov.sign_metadata {
            security.sign_metadata = v;
        }
        if let Some(v) = sec_ov.want_messages_signed {
            security.want_messages_signed = v;
        }
        if let Some(v) = sec_ov.want_assertions_signed {
            security.want_assertions_signed = v;
        }
        if let Some(ref rac) = sec_ov.requested_authn_context {
            security.requested_authn_context = match rac {
                Saml2RequestedAuthnContextOverride::Bool(true) => RequestedAuthnContext::Default,
                Saml2RequestedAuthnContextOverride::Bool(false) => RequestedAuthnContext::Disabled,
                Saml2RequestedAuthnContextOverride::List(list) => RequestedAuthnContext::Exact(list.clone()),
            };
        }
        if let Some(ref comparison) = sec_ov.requested_authn_context_comparison {
            if !matches!(comparison.as_str(), "exact" | "minimum" | "maximum" | "better") {
                return Err(Saml2Error::Configuration(
                    "`security.requestedAuthnContextComparison` must be exact, minimum, maximum, or better"
                        .to_owned(),
                ));
            }
            let contexts = match &security.requested_authn_context {
                RequestedAuthnContext::Disabled => Vec::new(),
                RequestedAuthnContext::Default => vec![AC_PASSWORD_PROTECTED.to_owned()],
                RequestedAuthnContext::Exact(c) | RequestedAuthnContext::Custom { contexts: c, .. } => {
                    c.clone()
                }
                _ => Vec::new(),
            };
            if !contexts.is_empty() {
                security.requested_authn_context = RequestedAuthnContext::Custom {
                    comparison: comparison.clone(),
                    contexts,
                };
            }
        }
        if let Some(ref sig_alg) = sec_ov.signature_algorithm {
            security.signature_algorithm = SignatureAlgorithm::from_uri(sig_alg)?;
        }
        if let Some(ref digest_alg) = sec_ov.digest_algorithm {
            security.digest_algorithm = DigestAlgorithm::from_uri(digest_alg)?;
        }
        if sec_ov.reject_deprecated_algorithm == Some(false) {
            log::warn!(
                "SAML2_ONELOGIN_OVERRIDES sets security.rejectDeprecatedAlgorithm=false; OxShelf still enforces SHA-2+ XML-DSig algorithms."
            );
        }
    }

    let mut idp = IdpConfig::new(idp_entity_id, idp_sso_url, idp_certs);
    idp.sso_binding = idp_sso_binding;
    idp.slo_url = idp_slo_url;
    idp.slo_response_url = idp_slo_response_url;
    idp.slo_binding = idp_slo_binding;

    let mut client_config = Saml2ClientConfig::new(sp, idp);
    client_config.security = security;

    if sp_only {
        client_config.sp.validate()?;
        client_config.security.validate()?;
    } else {
        client_config.validate()?;
    }
    Ok(client_config)
}

/// Generates SP metadata XML (`<md:EntityDescriptor>`) without requiring IdP configuration
/// or remote IdP metadata fetching.
pub fn build_sp_metadata_xml(config: &OxShelfConfig) -> Result<String, Saml2Error> {
    let client_config = build_saml2_client_config(config, None, true)?;
    build_sp_metadata(&client_config)
}

/// Builds a full validated [`Saml2Client`] for login, ACS verification, and SLO flows.
pub fn build_saml2_client(
    config: &OxShelfConfig,
    metadata: Option<&IdpMetadata>,
) -> Result<Saml2Client, Saml2Error> {
    let client_config = build_saml2_client_config(config, metadata, false)?;
    Saml2Client::new(client_config)
}

/// Typed error produced when extracting user details from a verified SAML2 assertion.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Saml2UserDetailsError {
    /// A scalar attribute (`email`, `external_id`, or a display-name part) had multiple values.
    #[error("SAML2 attribute `{attribute}` must be single-valued, received {count} values")]
    MultiValuedAttribute {
        /// Attribute name that carried multiple values.
        attribute: String,
        /// Number of values present.
        count: usize,
    },
}

/// User details parsed from a cryptographically verified [`SamlAssertion`].
#[derive(Clone, Eq, PartialEq)]
pub struct Saml2UserDetails {
    /// External authentication ID (`SAML2_EXTERNAL_ID_ATTRIBUTE` or `NameID`).
    pub external_id: String,
    /// Display name (joined `SAML2_DISPLAY_NAME_ATTRIBUTES`, falling back to `external_id`).
    pub name: String,
    /// Email address (`SAML2_EMAIL_ATTRIBUTE`, falling back to `NameID` when it is a valid email).
    pub email: Option<String>,
    /// Raw SAML `NameID` from the verified assertion.
    pub saml_id: String,
    /// Extracted group names from `SAML2_GROUP_ATTRIBUTE` (populated when `SAML2_USER_TO_GROUPS`).
    pub groups: Vec<String>,
}

impl fmt::Debug for Saml2UserDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Saml2UserDetails")
            .field("external_id", &self.external_id)
            .field("has_email", &self.email.is_some())
            .field("group_count", &self.groups.len())
            .finish()
    }
}

fn single_attribute_value<'a>(
    assertion: &'a SamlAssertion,
    attribute: &str,
) -> Result<Option<&'a str>, Saml2UserDetailsError> {
    let Some(values) = assertion.attributes.get(attribute) else {
        return Ok(None);
    };
    match values.as_slice() {
        [] => Ok(None),
        [single] => Ok(Some(single.as_str()).filter(|v| !v.is_empty())),
        many => Err(Saml2UserDetailsError::MultiValuedAttribute {
            attribute: attribute.to_owned(),
            count: many.len(),
        }),
    }
}

/// Checks whether `candidate` looks like a valid email address (matching PHP
/// `filter_var($value, FILTER_VALIDATE_EMAIL)` semantics for `NameID` email fallback).
#[must_use]
pub fn is_valid_email(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty()
        || trimmed.len() > 254
        || trimmed != candidate
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || local.len() > 64
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
    {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Extracts [`Saml2UserDetails`] from a cryptographically verified [`SamlAssertion`].
///
/// Hardening: returns [`Saml2UserDetailsError::MultiValuedAttribute`] instead of panicking or
/// silently truncating when `external_id`, `email`, or a display-name attribute has multiple values.
pub fn extract_saml2_user_details(
    assertion: &SamlAssertion,
    cfg: &Saml2Config,
) -> Result<Saml2UserDetails, Saml2UserDetailsError> {
    let external_id = match cfg.external_id_attribute.as_deref() {
        Some(attr) if !attr.is_empty() => single_attribute_value(assertion, attr)?
            .map(str::to_owned)
            .unwrap_or_else(|| assertion.name_id.clone()),
        _ => assertion.name_id.clone(),
    };

    let default_email = is_valid_email(&assertion.name_id).then(|| assertion.name_id.clone());
    let email = single_attribute_value(assertion, &cfg.email_attribute)?
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(default_email);

    let mut name_parts = Vec::new();
    for attr in &cfg.display_name_attributes {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(val) = single_attribute_value(assertion, trimmed)? {
            name_parts.push(val);
        }
    }
    let name = if name_parts.is_empty() {
        external_id.clone()
    } else {
        name_parts.join(" ")
    };

    let groups = if cfg.user_to_groups {
        assertion
            .attributes
            .get(&cfg.group_attribute)
            .cloned()
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(Saml2UserDetails {
        external_id,
        name,
        email,
        saml_id: assertion.name_id.clone(),
        groups,
    })
}

/// Builds the JSON response for `SAML2_DUMP_USER_DETAILS` after full verification.
///
/// Never includes raw XML, certificates, or private keys.
#[must_use]
pub fn build_saml2_dump_json(
    assertion: &SamlAssertion,
    details: &Saml2UserDetails,
    include_groups: bool,
) -> Value {
    let mut parsed = Map::new();
    parsed.insert("external_id".to_owned(), json!(details.external_id));
    parsed.insert("name".to_owned(), json!(details.name));
    parsed.insert("email".to_owned(), json!(details.email));
    parsed.insert("saml_id".to_owned(), json!(details.saml_id));
    if include_groups {
        parsed.insert("groups".to_owned(), json!(details.groups));
    }
    json!({
        "id_from_idp": assertion.name_id,
        "attrs_from_idp": assertion.attributes,
        "attrs_after_parsing": Value::Object(parsed),
    })
}

/// Kind of incoming HTTP-Redirect Single Logout (`GET /saml2/sls`) message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlsMessageKind {
    /// SP-initiated logout reply (`SAMLResponse` query parameter).
    LogoutResponse,
    /// IdP-initiated logout request (`SAMLRequest` query parameter).
    LogoutRequest,
}

/// Classifies an incoming raw HTTP-Redirect `/saml2/sls` query string without modifying encoding.
pub fn classify_raw_sls_query(raw_query: &str) -> Result<SlsMessageKind, Saml2Error> {
    let stripped = raw_query.strip_prefix('?').unwrap_or(raw_query);
    let mut has_request = false;
    let mut has_response = false;

    for pair in stripped.split('&').filter(|p| !p.is_empty()) {
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        let decoded_key = percent_decode_str(&key.replace('+', " "))
            .decode_utf8_lossy()
            .into_owned();
        if matches!(decoded_key.as_str(), "SAMLRequest" | "SAMLResponse") && decoded_key != key {
            return Err(Saml2Error::InvalidBinding(format!(
                "percent-encoded query parameter name `{decoded_key}`"
            )));
        }
        match key {
            "SAMLRequest" => {
                if has_request {
                    return Err(Saml2Error::InvalidBinding(
                        "duplicate query parameter `SAMLRequest`".to_owned(),
                    ));
                }
                has_request = true;
            }
            "SAMLResponse" => {
                if has_response {
                    return Err(Saml2Error::InvalidBinding(
                        "duplicate query parameter `SAMLResponse`".to_owned(),
                    ));
                }
                has_response = true;
            }
            _ => {}
        }
    }

    match (has_request, has_response) {
        (true, false) => Ok(SlsMessageKind::LogoutRequest),
        (false, true) => Ok(SlsMessageKind::LogoutResponse),
        (true, true) => Err(Saml2Error::InvalidBinding(
            "SLS query carries both `SAMLRequest` and `SAMLResponse`".to_owned(),
        )),
        (false, false) => Err(Saml2Error::InvalidBinding(
            "SLS query is missing `SAMLRequest` or `SAMLResponse`".to_owned(),
        )),
    }
}

/// Validates a `RelayState` redirect URL from `/saml2/sls` against OxShelf's configured `APP_URL`
/// origin and mount path via `laravel-rust-saml2-core`'s [`validate_relay_state`].
pub fn validate_sls_relay_state(relay_state: &str, config: &OxShelfConfig) -> Result<String, Saml2Error> {
    let app_url = config
        .url(&[])
        .map_err(|_| Saml2Error::Configuration("invalid APP_URL".to_owned()))?;
    let origin = app_url.origin().ascii_serialization();
    let validated = validate_relay_state(relay_state, &[origin.as_str()])?;
    let mount = config.mount_path();
    if !mount.is_empty() {
        let candidate_path = if validated.starts_with('/') {
            validated.split('?').next().unwrap_or(&validated).to_owned()
        } else {
            Url::parse(&validated)
                .map_err(|_| Saml2Error::InvalidRelayState("malformed RelayState URL".to_owned()))?
                .path()
                .to_owned()
        };
        let within_mount = candidate_path == mount
            || candidate_path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/'));
        if !within_mount {
            return Err(Saml2Error::InvalidRelayState(
                "RelayState path escapes configured APP_URL mount".to_owned(),
            ));
        }
    }
    Ok(validated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn acs_aead_roundtrip_binds_to_acs_id_and_caps_size() -> Result<(), Box<dyn std::error::Error>> {
        let key = AppKey::from_bytes([0x42; 32]);
        let acs_id = generate_acs_id();
        assert!(is_valid_acs_id(&acs_id));
        assert!(!is_valid_acs_id("short"));
        assert!(!is_valid_acs_id("bad-chars-inside"));

        let enc = encrypt_acs_response(&key, &acs_id, "PHNhbWxwOlJlc3BvbnNlLz4=")?;
        assert_eq!(
            decrypt_acs_response(&key, &acs_id, &enc)?,
            "PHNhbWxwOlJlc3BvbnNlLz4="
        );
        // Wrong AAD (different acs_id) must fail AEAD authentication.
        let other_id = generate_acs_id();
        assert!(matches!(
            decrypt_acs_response(&key, &other_id, &enc),
            Err(MfaError::AuthenticationFailed)
        ));
        // Oversized SAMLResponse fails before encryption.
        let oversized = "A".repeat(SAML2_MAX_ACS_PAYLOAD_BYTES + 1);
        assert!(matches!(
            encrypt_acs_response(&key, &acs_id, &oversized),
            Err(MfaError::EnvelopeTooLarge)
        ));
        Ok(())
    }

    #[test]
    fn replay_cache_ttl_uses_replay_cache_until_with_safety_margin() {
        assert_eq!(
            replay_cache_ttl(1_700_000_500, 1_700_000_000),
            Duration::from_secs(501)
        );
        assert_eq!(
            replay_cache_ttl(1_700_000_000, 1_700_000_000),
            Duration::from_secs(1)
        );
        assert_eq!(
            replay_cache_ttl(1_699_999_990, 1_700_000_000),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn extract_user_details_enforces_single_value_and_email_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("SAML2_EMAIL_ATTRIBUTE", "mail"),
            ("SAML2_DISPLAY_NAME_ATTRIBUTES", "givenName|sn"),
            ("SAML2_EXTERNAL_ID_ATTRIBUTE", "uid"),
            ("SAML2_USER_TO_GROUPS", "true"),
            ("SAML2_GROUP_ATTRIBUTE", "groups"),
        ])?;

        let mut attrs = BTreeMap::new();
        attrs.insert("uid".to_owned(), vec!["ext-42".to_owned()]);
        attrs.insert("givenName".to_owned(), vec!["Ada".to_owned()]);
        attrs.insert("sn".to_owned(), vec!["Lovelace".to_owned()]);
        attrs.insert(
            "groups".to_owned(),
            vec!["Editors".to_owned(), "Admins".to_owned()],
        );

        let assertion = SamlAssertion {
            response_id: "_resp1".to_owned(),
            assertion_id: "_assert1".to_owned(),
            in_response_to: None,
            issuer: "https://idp.example.test".to_owned(),
            name_id: "ada@example.test".to_owned(),
            name_id_format: Some(NAMEID_EMAIL_ADDRESS.to_owned()),
            session_index: Some("_sess1".to_owned()),
            session_not_on_or_after: None,
            attributes: attrs.clone(),
            friendly_attributes: BTreeMap::new(),
            not_on_or_after: 1_700_000_300,
            replay_cache_until: 1_700_000_480,
            response_signed: false,
            assertion_signed: true,
        };

        let details = extract_saml2_user_details(&assertion, cfg.saml2())?;
        assert_eq!(details.external_id, "ext-42");
        assert_eq!(details.name, "Ada Lovelace");
        // Missing `mail` falls back to NameID because it is a valid email.
        assert_eq!(details.email.as_deref(), Some("ada@example.test"));
        assert_eq!(details.groups, vec!["Editors", "Admins"]);

        let dump = build_saml2_dump_json(&assertion, &details, true);
        assert_eq!(dump["id_from_idp"], json!("ada@example.test"));
        assert_eq!(dump["attrs_after_parsing"]["external_id"], json!("ext-42"));
        assert_eq!(
            dump["attrs_after_parsing"]["groups"],
            json!(["Editors", "Admins"])
        );

        // Non-email NameID does NOT fall back as email.
        let mut non_email = assertion.clone();
        non_email.name_id = "not-an-email".to_owned();
        assert_eq!(extract_saml2_user_details(&non_email, cfg.saml2())?.email, None);

        // Multi-valued email and external_id return typed error (never truncate/panic).
        let mut multi_email = assertion.clone();
        multi_email.attributes.insert(
            "mail".to_owned(),
            vec!["a@example.test".to_owned(), "b@example.test".to_owned()],
        );
        assert_eq!(
            extract_saml2_user_details(&multi_email, cfg.saml2()),
            Err(Saml2UserDetailsError::MultiValuedAttribute {
                attribute: "mail".to_owned(),
                count: 2,
            })
        );

        let mut multi_id = assertion;
        multi_id
            .attributes
            .insert("uid".to_owned(), vec!["id-1".to_owned(), "id-2".to_owned()]);
        assert_eq!(
            extract_saml2_user_details(&multi_id, cfg.saml2()),
            Err(Saml2UserDetailsError::MultiValuedAttribute {
                attribute: "uid".to_owned(),
                count: 2,
            })
        );
        Ok(())
    }

    #[test]
    fn classify_sls_and_validate_relay_state() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            classify_raw_sls_query("SAMLResponse=abc&SigAlg=def&Signature=ghi")?,
            SlsMessageKind::LogoutResponse
        );
        assert_eq!(
            classify_raw_sls_query("SAMLRequest=abc&RelayState=%2fhome")?,
            SlsMessageKind::LogoutRequest
        );
        assert!(classify_raw_sls_query("SAMLRequest=a&SAMLResponse=b").is_err());
        assert!(classify_raw_sls_query("RelayState=%2fhome").is_err());
        assert!(classify_raw_sls_query("SAML%52esponse=abc").is_err());

        let cfg = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test/kb")])?;
        assert_eq!(
            validate_sls_relay_state("https://wiki.example.test/kb/login?prevent_auto_init=true", &cfg)?,
            "https://wiki.example.test/kb/login?prevent_auto_init=true"
        );
        assert_eq!(validate_sls_relay_state("/kb/books", &cfg)?, "/kb/books");
        assert!(validate_sls_relay_state("https://evil.example/kb", &cfg).is_err());
        assert!(validate_sls_relay_state("//evil.example/kb", &cfg).is_err());
        assert!(validate_sls_relay_state("javascript:alert(1)", &cfg).is_err());
        assert!(validate_sls_relay_state("/outside", &cfg).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn fetch_idp_metadata_bytes_rejects_http_before_network_or_fetcher()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::net::TcpListener;

        struct CountingFetcher(Arc<AtomicUsize>);
        impl Saml2MetadataFetcher for CountingFetcher {
            fn fetch<'a>(&'a self, _url: &'a str) -> Saml2MetadataFuture<'a> {
                let hits = Arc::clone(&self.0);
                Box::pin(async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Ok(b"<EntityDescriptor/>".to_vec())
                })
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let tcp_hits = Arc::new(AtomicUsize::new(0));
        let tcp_hits_task = Arc::clone(&tcp_hits);
        let server = tokio::spawn(async move {
            if let Ok((_stream, _)) = listener.accept().await {
                tcp_hits_task.fetch_add(1, Ordering::SeqCst);
            }
        });

        let validator = SsrUrlValidator::new("*", true);
        let http_url = format!("http://127.0.0.1:{port}/metadata.xml");
        assert!(matches!(
            fetch_idp_metadata_bytes(&http_url, &validator, None).await,
            Err(Saml2Error::InvalidMetadata(_))
        ));
        assert_eq!(
            tcp_hits.load(Ordering::SeqCst),
            0,
            "http:// metadata URL must fail before any TCP connect"
        );

        let fetcher_hits = Arc::new(AtomicUsize::new(0));
        let fetcher = CountingFetcher(Arc::clone(&fetcher_hits));
        assert!(matches!(
            fetch_idp_metadata_bytes(&http_url, &validator, Some(&fetcher)).await,
            Err(Saml2Error::InvalidMetadata(_))
        ));
        assert_eq!(
            fetcher_hits.load(Ordering::SeqCst),
            0,
            "http:// metadata URL must fail before invoking custom fetcher"
        );

        // https:// still works through the injected test fetcher.
        let ok = fetch_idp_metadata_bytes(
            "https://idp.example.test/metadata.xml",
            &validator,
            Some(&fetcher),
        )
        .await?;
        assert_eq!(ok, b"<EntityDescriptor/>");
        assert_eq!(fetcher_hits.load(Ordering::SeqCst), 1);

        server.abort();
        Ok(())
    }
}
