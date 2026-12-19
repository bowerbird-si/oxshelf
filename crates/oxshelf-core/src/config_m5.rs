//! M5 authentication, SSO, Socialite, and application-key configuration parsing.

use std::{fmt, path::PathBuf};

use base64::Engine as _;
use serde::Deserialize;
use subtle::ConstantTimeEq;
use url::Url;
use zeroize::Zeroize;

use crate::{
    access::github_org::Organization,
    config::{ConfigError, bool_setting, enabled_setting},
};

/// Redacted secret string that zeroizes its buffer on drop.
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Exposes the raw secret value to an explicit consumer.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.0.as_bytes()))
    }
}

impl Eq for SecretString {}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Self)
    }
}

/// Validated 32-byte Laravel `APP_KEY` for AES-256-CBC legacy reads and AES-256-GCM writes.
#[derive(Clone)]
pub struct AppKey([u8; 32]);

impl AppKey {
    /// Parses a Laravel `APP_KEY` (`base64:<44 chars>` or a raw 32-byte string).
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        // `Zeroizing` wipes the intermediate buffer on every path (`Vec -> [u8; 32]` conversion
        // would free the heap copy without clearing it).
        let bytes = zeroize::Zeroizing::new(if let Some(encoded) = raw.strip_prefix("base64:") {
            base64::engine::general_purpose::STANDARD
                .decode(encoded.as_bytes())
                .map_err(|_| ConfigError::Invalid("APP_KEY"))?
        } else {
            raw.as_bytes().to_vec()
        });
        let mut key = Self([0; 32]);
        if bytes.len() != key.0.len() {
            return Err(ConfigError::Invalid("APP_KEY"));
        }
        key.0.copy_from_slice(&bytes);
        Ok(key)
    }

    /// Creates a key directly from 32 raw bytes.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Exposes the 32-byte key material.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for AppKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AppKey([REDACTED])")
    }
}

impl PartialEq for AppKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for AppKey {}

/// Active BookStack authentication driver (`AUTH_METHOD`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum AuthMethod {
    /// Local email/password authentication.
    #[default]
    Standard,
    /// LDAP directory authentication.
    Ldap,
    /// SAML 2.0 single sign-on.
    Saml2,
    /// OpenID Connect single sign-on.
    Oidc,
}

impl AuthMethod {
    /// Parses `AUTH_METHOD`, failing closed on unknown values.
    pub fn parse(value: Option<&str>) -> Result<Self, ConfigError> {
        match value.map(str::trim) {
            None | Some("standard") => Ok(Self::Standard),
            Some("ldap") => Ok(Self::Ldap),
            Some("saml2") => Ok(Self::Saml2),
            Some("oidc") => Ok(Self::Oidc),
            Some(_) => Err(ConfigError::Invalid("AUTH_METHOD")),
        }
    }

    /// Returns the BookStack guard / auth-method string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Ldap => "ldap",
            Self::Saml2 => "saml2",
            Self::Oidc => "oidc",
        }
    }
}

/// Parsed LDAP configuration (`services.ldap`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LdapConfig {
    /// Normalized server URI (`ldap://` prefixed when bare `host[:port]`).
    pub server: Option<String>,
    /// Dump raw and parsed LDAP user attributes instead of signing in.
    pub dump_user_details: bool,
    /// Dump the five-stage LDAP group sync trace instead of signing in.
    pub dump_user_groups: bool,
    /// Optional bind DN for the system search account.
    pub dn: Option<String>,
    /// Optional password for the system search account (redacted in `Debug`).
    pub pass: Option<SecretString>,
    /// Base DN for user searches.
    pub base_dn: Option<String>,
    /// Search filter template supporting `{user}` and `${user}`.
    pub user_filter: String,
    /// Optional LDAP protocol version (`2` or `3`).
    pub version: Option<u8>,
    /// External-ID attribute name (`BIN;` prefix supported).
    pub id_attribute: String,
    /// Email attribute name.
    pub email_attribute: String,
    /// Display-name attribute list split on `|`.
    pub display_name_attributes: Vec<String>,
    /// Whether to follow LDAP referrals.
    pub follow_referrals: bool,
    /// Whether to sync LDAP groups to roles on login.
    pub user_to_groups: bool,
    /// Attribute holding group DNs.
    pub group_attribute: String,
    /// Whether group sync detaches unmatched roles.
    pub remove_from_groups: bool,
    /// Explicit opt-in to skip LDAP TLS certificate verification.
    pub tls_insecure: bool,
    /// Optional custom CA certificate file or directory.
    pub tls_ca_cert: Option<PathBuf>,
    /// Require StartTLS upgrade on plain `ldap://` connections.
    pub start_tls: bool,
    /// Optional binary thumbnail avatar attribute.
    pub thumbnail_attribute: Option<String>,
}

impl LdapConfig {
    /// Returns `true` when the system bind should be anonymous (both `LDAP_DN` and `LDAP_PASS` unset).
    pub fn is_anonymous_bind(&self) -> bool {
        self.dn.is_none() && self.pass.is_none()
    }

    pub(crate) fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, ConfigError> {
        let server = match enabled_setting(get("LDAP_SERVER").map(str::trim)) {
            Some(raw) => {
                if raw.chars().any(char::is_control) {
                    return Err(ConfigError::Invalid("LDAP_SERVER"));
                }
                let normalized = if raw.starts_with("ldaps://") || raw.starts_with("ldap://") {
                    raw.to_owned()
                } else {
                    format!("ldap://{raw}")
                };
                Some(normalized)
            }
            None => None,
        };
        let version = match enabled_setting(get("LDAP_VERSION").map(str::trim)) {
            Some(raw) => match raw.parse::<u8>() {
                Ok(v @ (2 | 3)) => Some(v),
                _ => return Err(ConfigError::Invalid("LDAP_VERSION")),
            },
            None => None,
        };
        let tls_ca_cert = match enabled_setting(get("LDAP_TLS_CA_CERT").map(str::trim)) {
            Some(raw) => {
                if raw.chars().any(char::is_control) {
                    return Err(ConfigError::Invalid("LDAP_TLS_CA_CERT"));
                }
                Some(PathBuf::from(raw))
            }
            None => None,
        };
        let dn = enabled_setting(get("LDAP_DN").map(str::trim)).map(str::to_owned);
        let pass = enabled_setting(get("LDAP_PASS")).map(SecretString::new);
        let base_dn = enabled_setting(get("LDAP_BASE_DN").map(str::trim)).map(str::to_owned);
        let user_filter = get("LDAP_USER_FILTER")
            .filter(|v| !v.is_empty())
            .unwrap_or("(&(uid={user}))")
            .to_owned();
        let id_attribute = get("LDAP_ID_ATTRIBUTE")
            .filter(|v| !v.is_empty())
            .unwrap_or("uid")
            .to_owned();
        let email_attribute = get("LDAP_EMAIL_ATTRIBUTE")
            .filter(|v| !v.is_empty())
            .unwrap_or("mail")
            .to_owned();
        let display_name_attributes = split_pipe(
            get("LDAP_DISPLAY_NAME_ATTRIBUTE")
                .filter(|v| !v.is_empty())
                .unwrap_or("cn"),
        );
        let group_attribute = get("LDAP_GROUP_ATTRIBUTE")
            .filter(|v| !v.is_empty())
            .unwrap_or("memberOf")
            .to_owned();
        let thumbnail_attribute =
            enabled_setting(get("LDAP_THUMBNAIL_ATTRIBUTE").map(str::trim)).map(str::to_owned);

        // Default `LDAP_START_TLS` to `true` for `ldap://` (and unset) servers so credentials are
        // never sent in cleartext by default. When `LDAP_SERVER` uses implicit `ldaps://` and
        // `LDAP_START_TLS` is unset, default to `false` so `ldaps://` works without conflict.
        let default_start_tls = !server.as_deref().is_some_and(|s| s.starts_with("ldaps://"));

        Ok(Self {
            server,
            dump_user_details: bool_setting(get("LDAP_DUMP_USER_DETAILS"), "LDAP_DUMP_USER_DETAILS", false)?,
            dump_user_groups: bool_setting(get("LDAP_DUMP_USER_GROUPS"), "LDAP_DUMP_USER_GROUPS", false)?,
            dn,
            pass,
            base_dn,
            user_filter,
            version,
            id_attribute,
            email_attribute,
            display_name_attributes,
            follow_referrals: bool_setting(get("LDAP_FOLLOW_REFERRALS"), "LDAP_FOLLOW_REFERRALS", false)?,
            user_to_groups: bool_setting(get("LDAP_USER_TO_GROUPS"), "LDAP_USER_TO_GROUPS", false)?,
            group_attribute,
            remove_from_groups: bool_setting(
                get("LDAP_REMOVE_FROM_GROUPS"),
                "LDAP_REMOVE_FROM_GROUPS",
                false,
            )?,
            tls_insecure: bool_setting(get("LDAP_TLS_INSECURE"), "LDAP_TLS_INSECURE", false)?,
            tls_ca_cert,
            start_tls: bool_setting(get("LDAP_START_TLS"), "LDAP_START_TLS", default_start_tls)?,
            thumbnail_attribute,
        })
    }
}

/// Requested AuthnContext policy for SAML2 AuthnRequests (`SAML2_IDP_AUTHNCONTEXT`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Saml2AuthnContext {
    /// BookStack default (`true`): request `PasswordProtectedTransport`.
    #[default]
    Default,
    /// Explicitly disabled (`false`): omit `RequestedAuthnContext`.
    Disabled,
    /// Explicit space-separated list of AuthnContextClassRef URIs.
    Explicit(Vec<String>),
}

/// Allowlisted `SAML2_ONELOGIN_OVERRIDES` service-provider overrides.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saml2SpOverrides {
    /// Custom SP entity ID override.
    #[serde(rename = "entityId")]
    pub entity_id: Option<String>,
    /// Custom NameIDFormat override.
    #[serde(rename = "NameIDFormat")]
    pub name_id_format: Option<String>,
    /// SP certificate override.
    pub x509cert: Option<String>,
    /// SP private key override (redacted in `Debug`).
    #[serde(rename = "privateKey")]
    pub private_key: Option<SecretString>,
}

/// Allowlisted SAML2 endpoint override.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saml2EndpointOverride {
    /// Endpoint URL.
    pub url: Option<String>,
    /// Optional separate response URL (for SLO).
    #[serde(rename = "responseUrl")]
    pub response_url: Option<String>,
    /// SAML binding URN.
    pub binding: Option<String>,
}

/// Allowlisted multi-certificate IdP configuration (`idp.x509certMulti`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saml2MultiCertOverrides {
    /// Signing certificates.
    #[serde(default)]
    pub signing: Vec<String>,
    /// Encryption certificates.
    #[serde(default)]
    pub encryption: Vec<String>,
}

/// Allowlisted `SAML2_ONELOGIN_OVERRIDES` IdP overrides.
///
/// `certFingerprint` and `certFingerprintAlgorithm` are intentionally omitted and rejected.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saml2IdpOverrides {
    /// IdP entity ID override.
    #[serde(rename = "entityId")]
    pub entity_id: Option<String>,
    /// Single IdP certificate override.
    pub x509cert: Option<String>,
    /// Multiple IdP certificates for key rollover.
    #[serde(rename = "x509certMulti")]
    pub x509cert_multi: Option<Saml2MultiCertOverrides>,
    /// IdP SSO endpoint override.
    #[serde(rename = "singleSignOnService")]
    pub single_sign_on_service: Option<Saml2EndpointOverride>,
    /// IdP SLO endpoint override.
    #[serde(rename = "singleLogoutService")]
    pub single_logout_service: Option<Saml2EndpointOverride>,
}

/// Allowlisted `SAML2_ONELOGIN_OVERRIDES` security overrides.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saml2SecurityOverrides {
    /// Encrypt NameID in requests.
    #[serde(rename = "nameIdEncrypted")]
    pub name_id_encrypted: Option<bool>,
    /// Sign AuthnRequests.
    #[serde(rename = "authnRequestsSigned")]
    pub authn_requests_signed: Option<bool>,
    /// Sign LogoutRequests.
    #[serde(rename = "logoutRequestSigned")]
    pub logout_request_signed: Option<bool>,
    /// Sign LogoutResponses.
    #[serde(rename = "logoutResponseSigned")]
    pub logout_response_signed: Option<bool>,
    /// Sign SP metadata.
    #[serde(rename = "signMetadata")]
    pub sign_metadata: Option<bool>,
    /// Require signed responses/messages.
    #[serde(rename = "wantMessagesSigned")]
    pub want_messages_signed: Option<bool>,
    /// Require encrypted assertions.
    #[serde(rename = "wantAssertionsEncrypted")]
    pub want_assertions_encrypted: Option<bool>,
    /// Require signed assertions.
    #[serde(rename = "wantAssertionsSigned")]
    pub want_assertions_signed: Option<bool>,
    /// Require NameID in assertions.
    #[serde(rename = "wantNameId")]
    pub want_name_id: Option<bool>,
    /// Require encrypted NameID.
    #[serde(rename = "wantNameIdEncrypted")]
    pub want_name_id_encrypted: Option<bool>,
    /// Requested AuthnContext override.
    #[serde(rename = "requestedAuthnContext")]
    pub requested_authn_context: Option<Saml2RequestedAuthnContextOverride>,
    /// AuthnContext comparison operator (`exact`, `minimum`, `maximum`, `better`).
    #[serde(rename = "requestedAuthnContextComparison")]
    pub requested_authn_context_comparison: Option<String>,
    /// XML validation flag; `false` is rejected.
    #[serde(rename = "wantXMLValidation")]
    pub want_xml_validation: Option<bool>,
    /// ADFS lowercase URL encoding compatibility flag.
    #[serde(rename = "lowercaseUrlencoding")]
    pub lowercase_urlencoding: Option<bool>,
    /// Reject deprecated SHA-1 algorithms (defaults to `true`; `false` is explicit opt-out).
    #[serde(rename = "rejectDeprecatedAlgorithm")]
    pub reject_deprecated_algorithm: Option<bool>,
    /// XML-DSig signature algorithm URI.
    #[serde(rename = "signatureAlgorithm")]
    pub signature_algorithm: Option<String>,
    /// XML-DSig digest algorithm URI.
    #[serde(rename = "digestAlgorithm")]
    pub digest_algorithm: Option<String>,
}

/// Typed `security.requestedAuthnContext` JSON override value.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
pub enum Saml2RequestedAuthnContextOverride {
    /// Boolean enable/disable.
    Bool(bool),
    /// Explicit list of context class URIs.
    List(Vec<String>),
}

/// Typed allowlist parsed from `SAML2_ONELOGIN_OVERRIDES`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saml2Overrides {
    /// Strict SAML validation; `false` is rejected.
    pub strict: Option<bool>,
    /// Debug toggle.
    pub debug: Option<bool>,
    /// Optional base URL override.
    pub baseurl: Option<String>,
    /// SP overrides.
    pub sp: Option<Saml2SpOverrides>,
    /// IdP overrides.
    pub idp: Option<Saml2IdpOverrides>,
    /// Security overrides.
    pub security: Option<Saml2SecurityOverrides>,
}

impl Saml2Overrides {
    fn parse(raw: Option<&str>) -> Result<Self, ConfigError> {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::default());
        };
        let parsed: Self =
            serde_json::from_str(raw).map_err(|_| ConfigError::Invalid("SAML2_ONELOGIN_OVERRIDES"))?;
        if parsed.strict == Some(false) {
            return Err(ConfigError::Invalid("SAML2_ONELOGIN_OVERRIDES"));
        }
        if parsed
            .security
            .as_ref()
            .is_some_and(|sec| sec.want_xml_validation == Some(false))
        {
            return Err(ConfigError::Invalid("SAML2_ONELOGIN_OVERRIDES"));
        }
        Ok(parsed)
    }
}

/// Parsed SAML 2.0 configuration (`saml2.php`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Saml2Config {
    /// Display name shown on the login button (`SAML2_NAME`, default `"SSO"`).
    pub name: String,
    /// Dump validated SAML2 attributes instead of signing in.
    pub dump_user_details: bool,
    /// Attribute holding the user's email address.
    pub email_attribute: String,
    /// Display-name attribute list split on `|`.
    pub display_name_attributes: Vec<String>,
    /// Optional attribute holding the external user ID (defaults to NameID).
    pub external_id_attribute: Option<String>,
    /// Whether to sync SAML2 groups to roles on login.
    pub user_to_groups: bool,
    /// Attribute holding group names.
    pub group_attribute: String,
    /// Whether group sync detaches unmatched roles.
    pub remove_from_groups: bool,
    /// Whether to autoload IdP settings from `SAML2_IDP_ENTITYID`.
    pub autoload_metadata: bool,
    /// IdP entity ID (or metadata URL when `autoload_metadata` is true).
    pub idp_entity_id: Option<String>,
    /// IdP SSO endpoint URL.
    pub idp_sso: Option<Url>,
    /// IdP SLO endpoint URL.
    pub idp_slo: Option<Url>,
    /// IdP X.509 signing certificate.
    pub idp_x509: Option<String>,
    /// Requested AuthnContext policy.
    pub idp_authn_context: Saml2AuthnContext,
    /// SP X.509 certificate. Setting this enables request/response signing.
    pub sp_x509: Option<String>,
    /// SP X.509 private key (redacted in `Debug`).
    pub sp_x509_key: Option<SecretString>,
    /// Whether AuthnRequests are signed (defaults to `sp_x509.is_some()`).
    pub authn_requests_signed: bool,
    /// Whether LogoutRequests are signed (defaults to `sp_x509.is_some()`).
    pub logout_request_signed: bool,
    /// Whether LogoutResponses are signed (defaults to `sp_x509.is_some()`).
    pub logout_response_signed: bool,
    /// Allowlisted overrides from `SAML2_ONELOGIN_OVERRIDES`.
    pub overrides: Saml2Overrides,
}

impl Saml2Config {
    pub(crate) fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, ConfigError> {
        let autoload_metadata =
            bool_setting(get("SAML2_AUTOLOAD_METADATA"), "SAML2_AUTOLOAD_METADATA", false)?;
        let idp_entity_id = enabled_setting(get("SAML2_IDP_ENTITYID").map(str::trim)).map(str::to_owned);
        if autoload_metadata && let Some(ref entity_id) = idp_entity_id {
            parse_http_url(entity_id, "SAML2_IDP_ENTITYID", true)?;
        }
        let idp_sso = match enabled_setting(get("SAML2_IDP_SSO").map(str::trim)) {
            Some(raw) => Some(parse_http_url(raw, "SAML2_IDP_SSO", false)?),
            None => None,
        };
        let idp_slo = match enabled_setting(get("SAML2_IDP_SLO").map(str::trim)) {
            Some(raw) => Some(parse_http_url(raw, "SAML2_IDP_SLO", false)?),
            None => None,
        };
        let idp_x509 = enabled_setting(get("SAML2_IDP_x509").map(str::trim)).map(str::to_owned);
        let sp_x509 = enabled_setting(get("SAML2_SP_x509").map(str::trim)).map(str::to_owned);
        let sp_x509_key = enabled_setting(get("SAML2_SP_x509_KEY")).map(SecretString::new);
        let idp_authn_context = match get("SAML2_IDP_AUTHNCONTEXT").map(str::trim) {
            None => Saml2AuthnContext::Default,
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "true" | "(true)" | "1" => Saml2AuthnContext::Default,
                "false" | "(false)" | "0" => Saml2AuthnContext::Disabled,
                "" => return Err(ConfigError::Invalid("SAML2_IDP_AUTHNCONTEXT")),
                _ => {
                    let contexts: Vec<String> = raw
                        .split(' ')
                        .filter(|part| !part.is_empty())
                        .map(str::to_owned)
                        .collect();
                    if contexts.is_empty() {
                        return Err(ConfigError::Invalid("SAML2_IDP_AUTHNCONTEXT"));
                    }
                    Saml2AuthnContext::Explicit(contexts)
                }
            },
        };
        let overrides = Saml2Overrides::parse(get("SAML2_ONELOGIN_OVERRIDES"))?;
        let has_sp_cert = sp_x509.is_some();
        let sec = overrides.security.as_ref();

        Ok(Self {
            name: get("SAML2_NAME")
                .filter(|v| !v.is_empty())
                .unwrap_or("SSO")
                .to_owned(),
            dump_user_details: bool_setting(
                get("SAML2_DUMP_USER_DETAILS"),
                "SAML2_DUMP_USER_DETAILS",
                false,
            )?,
            email_attribute: get("SAML2_EMAIL_ATTRIBUTE")
                .filter(|v| !v.is_empty())
                .unwrap_or("email")
                .to_owned(),
            display_name_attributes: split_pipe(
                get("SAML2_DISPLAY_NAME_ATTRIBUTES")
                    .filter(|v| !v.is_empty())
                    .unwrap_or("username"),
            ),
            external_id_attribute: get("SAML2_EXTERNAL_ID_ATTRIBUTE")
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            user_to_groups: bool_setting(get("SAML2_USER_TO_GROUPS"), "SAML2_USER_TO_GROUPS", false)?,
            group_attribute: get("SAML2_GROUP_ATTRIBUTE")
                .filter(|v| !v.is_empty())
                .unwrap_or("group")
                .to_owned(),
            remove_from_groups: bool_setting(
                get("SAML2_REMOVE_FROM_GROUPS"),
                "SAML2_REMOVE_FROM_GROUPS",
                false,
            )?,
            autoload_metadata,
            idp_entity_id,
            idp_sso,
            idp_slo,
            idp_x509,
            idp_authn_context,
            sp_x509,
            sp_x509_key,
            authn_requests_signed: sec.and_then(|s| s.authn_requests_signed).unwrap_or(has_sp_cert),
            logout_request_signed: sec.and_then(|s| s.logout_request_signed).unwrap_or(has_sp_cert),
            logout_response_signed: sec.and_then(|s| s.logout_response_signed).unwrap_or(has_sp_cert),
            overrides,
        })
    }
}

/// Allowed asymmetric JWT signature algorithms for OIDC ID tokens (`OIDC_ALLOWED_ALGS`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum OidcAlg {
    /// RSASSA-PKCS1-v1_5 SHA-256 (BookStack default).
    Rs256,
    /// RSASSA-PKCS1-v1_5 SHA-384.
    Rs384,
    /// RSASSA-PKCS1-v1_5 SHA-512.
    Rs512,
    /// RSASSA-PSS SHA-256.
    Ps256,
    /// RSASSA-PSS SHA-384.
    Ps384,
    /// RSASSA-PSS SHA-512.
    Ps512,
    /// ECDSA P-256 SHA-256.
    Es256,
    /// ECDSA P-384 SHA-384.
    Es384,
}

impl OidcAlg {
    /// Returns the JWA algorithm name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Rs384 => "RS384",
            Self::Rs512 => "RS512",
            Self::Ps256 => "PS256",
            Self::Ps384 => "PS384",
            Self::Ps512 => "PS512",
            Self::Es256 => "ES256",
            Self::Es384 => "ES384",
        }
    }

    fn parse(raw: &str) -> Result<Self, ConfigError> {
        match raw.trim() {
            "RS256" => Ok(Self::Rs256),
            "RS384" => Ok(Self::Rs384),
            "RS512" => Ok(Self::Rs512),
            "PS256" => Ok(Self::Ps256),
            "PS384" => Ok(Self::Ps384),
            "PS512" => Ok(Self::Ps512),
            "ES256" => Ok(Self::Es256),
            "ES384" => Ok(Self::Es384),
            _ => Err(ConfigError::Invalid("OIDC_ALLOWED_ALGS")),
        }
    }
}

/// RP-initiated logout endpoint mode (`OIDC_END_SESSION_ENDPOINT`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum OidcEndSessionEndpoint {
    /// RP-initiated logout disabled (`false`, default).
    #[default]
    Disabled,
    /// Use the discovered `end_session_endpoint` (`true`).
    Discover,
    /// Force a configured HTTPS URL.
    Url(Url),
}

/// Parsed OpenID Connect configuration (`oidc.php` + OxShelf `OIDC_ALLOWED_ALGS`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OidcConfig {
    /// Display name shown on the login button (`OIDC_NAME`, default `"SSO"`).
    pub name: String,
    /// Dump validated ID-token claims instead of signing in.
    pub dump_user_details: bool,
    /// Display-name claim list split on `|`.
    pub display_name_claims: Vec<String>,
    /// Claim used for `users.external_auth_id` (default `"sub"`).
    pub external_id_claim: String,
    /// OAuth2 client ID.
    pub client_id: Option<String>,
    /// OAuth2 client secret (redacted in `Debug`).
    pub client_secret: Option<SecretString>,
    /// OIDC issuer URL (must use `https://`).
    pub issuer: Option<Url>,
    /// Enable `.well-known/openid-configuration` discovery.
    pub discover: bool,
    /// Local `file://` public key path.
    pub public_key: Option<String>,
    /// Authorization endpoint (`https://`).
    pub authorization_endpoint: Option<Url>,
    /// Token endpoint (`https://`).
    pub token_endpoint: Option<Url>,
    /// Userinfo endpoint (`https://`).
    pub userinfo_endpoint: Option<Url>,
    /// End-session endpoint mode (`Disabled`, `Discover`, or explicit `https://` URL).
    pub end_session_endpoint: OidcEndSessionEndpoint,
    /// Additional scopes beyond `openid profile email`.
    pub additional_scopes: Vec<String>,
    /// Whether to fetch avatars from the `picture` claim via `SsrUrlValidator`.
    pub fetch_avatar: bool,
    /// Whether to sync OIDC groups to roles on login.
    pub user_to_groups: bool,
    /// Dot-path to the groups claim (default `"groups"`).
    pub groups_claim: String,
    /// Whether group sync detaches unmatched roles.
    pub remove_from_groups: bool,
    /// Explicit ID-token JWS algorithm allowlist (default `[RS256]`).
    pub allowed_algs: Vec<OidcAlg>,
}

impl OidcConfig {
    pub(crate) fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, ConfigError> {
        let issuer = match get("OIDC_ISSUER").map(str::trim).filter(|v| !v.is_empty()) {
            Some(raw) => Some(parse_http_url(raw, "OIDC_ISSUER", true)?),
            None => None,
        };
        let public_key = match get("OIDC_PUBLIC_KEY").map(str::trim).filter(|v| !v.is_empty()) {
            Some(raw) => {
                let path = raw
                    .strip_prefix("file://")
                    .filter(|p| !p.is_empty() && !p.chars().any(char::is_control))
                    .ok_or(ConfigError::Invalid("OIDC_PUBLIC_KEY"))?;
                let _ = path;
                Some(raw.to_owned())
            }
            None => None,
        };
        let authorization_endpoint = match get("OIDC_AUTH_ENDPOINT").map(str::trim).filter(|v| !v.is_empty())
        {
            Some(raw) => Some(parse_http_url(raw, "OIDC_AUTH_ENDPOINT", true)?),
            None => None,
        };
        let token_endpoint = match get("OIDC_TOKEN_ENDPOINT")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(raw) => Some(parse_http_url(raw, "OIDC_TOKEN_ENDPOINT", true)?),
            None => None,
        };
        let userinfo_endpoint = match get("OIDC_USERINFO_ENDPOINT")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(raw) => Some(parse_http_url(raw, "OIDC_USERINFO_ENDPOINT", true)?),
            None => None,
        };
        let end_session_endpoint = match get("OIDC_END_SESSION_ENDPOINT").map(str::trim) {
            None => OidcEndSessionEndpoint::Disabled,
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "" | "false" | "(false)" | "0" => OidcEndSessionEndpoint::Disabled,
                "true" | "(true)" | "1" => OidcEndSessionEndpoint::Discover,
                _ => OidcEndSessionEndpoint::Url(parse_http_url(raw, "OIDC_END_SESSION_ENDPOINT", true)?),
            },
        };
        let additional_scopes = get("OIDC_ADDITIONAL_SCOPES")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let allowed_algs = match get("OIDC_ALLOWED_ALGS") {
            None => vec![OidcAlg::Rs256],
            Some(raw) => {
                let mut algs = Vec::new();
                for token in raw.split(',') {
                    let alg = OidcAlg::parse(token)?;
                    if !algs.contains(&alg) {
                        algs.push(alg);
                    }
                }
                if algs.is_empty() {
                    return Err(ConfigError::Invalid("OIDC_ALLOWED_ALGS"));
                }
                algs
            }
        };

        Ok(Self {
            name: get("OIDC_NAME")
                .filter(|v| !v.is_empty())
                .unwrap_or("SSO")
                .to_owned(),
            dump_user_details: bool_setting(get("OIDC_DUMP_USER_DETAILS"), "OIDC_DUMP_USER_DETAILS", false)?,
            display_name_claims: split_pipe(
                get("OIDC_DISPLAY_NAME_CLAIMS")
                    .filter(|v| !v.is_empty())
                    .unwrap_or("name"),
            ),
            external_id_claim: get("OIDC_EXTERNAL_ID_CLAIM")
                .filter(|v| !v.is_empty())
                .unwrap_or("sub")
                .to_owned(),
            client_id: get("OIDC_CLIENT_ID")
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            client_secret: get("OIDC_CLIENT_SECRET")
                .filter(|v| !v.is_empty())
                .map(SecretString::new),
            issuer,
            discover: bool_setting(get("OIDC_ISSUER_DISCOVER"), "OIDC_ISSUER_DISCOVER", false)?,
            public_key,
            authorization_endpoint,
            token_endpoint,
            userinfo_endpoint,
            end_session_endpoint,
            additional_scopes,
            fetch_avatar: bool_setting(get("OIDC_FETCH_AVATAR"), "OIDC_FETCH_AVATAR", false)?,
            user_to_groups: bool_setting(get("OIDC_USER_TO_GROUPS"), "OIDC_USER_TO_GROUPS", false)?,
            groups_claim: get("OIDC_GROUPS_CLAIM")
                .filter(|v| !v.is_empty())
                .unwrap_or("groups")
                .to_owned(),
            remove_from_groups: bool_setting(
                get("OIDC_REMOVE_FROM_GROUPS"),
                "OIDC_REMOVE_FROM_GROUPS",
                false,
            )?,
            allowed_algs,
        })
    }
}

/// The 10 built-in BookStack Socialite drivers in `SocialDriverManager::$validDrivers` order.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SocialDriver {
    /// Google OAuth2.
    Google,
    /// GitHub OAuth2.
    Github,
    /// Facebook OAuth2.
    Facebook,
    /// Slack OAuth2.
    Slack,
    /// Twitter OAuth 1.0a.
    Twitter,
    /// Microsoft Azure AD / Entra ID OAuth2.
    Azure,
    /// Okta OAuth2.
    Okta,
    /// GitLab OAuth2 (cloud or self-hosted).
    Gitlab,
    /// Twitch OAuth2.
    Twitch,
    /// Discord OAuth2.
    Discord,
}

impl SocialDriver {
    /// All 10 built-in drivers in `SocialDriverManager::$validDrivers` order.
    pub const ALL: [Self; 10] = [
        Self::Google,
        Self::Github,
        Self::Facebook,
        Self::Slack,
        Self::Twitter,
        Self::Azure,
        Self::Okta,
        Self::Gitlab,
        Self::Twitch,
        Self::Discord,
    ];

    /// Parses a driver identifier (trimmed and ASCII-lowercased).
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "google" => Some(Self::Google),
            "github" => Some(Self::Github),
            "facebook" => Some(Self::Facebook),
            "slack" => Some(Self::Slack),
            "twitter" => Some(Self::Twitter),
            "azure" => Some(Self::Azure),
            "okta" => Some(Self::Okta),
            "gitlab" => Some(Self::Gitlab),
            "twitch" => Some(Self::Twitch),
            "discord" => Some(Self::Discord),
            _ => None,
        }
    }

    /// Lowercase route and database driver identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Github => "github",
            Self::Facebook => "facebook",
            Self::Slack => "slack",
            Self::Twitter => "twitter",
            Self::Azure => "azure",
            Self::Okta => "okta",
            Self::Gitlab => "gitlab",
            Self::Twitch => "twitch",
            Self::Discord => "discord",
        }
    }

    /// Display name matching BookStack `app/Config/services.php`.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::Github => "GitHub",
            Self::Facebook => "Facebook",
            Self::Slack => "Slack",
            Self::Twitter => "Twitter",
            Self::Azure => "Microsoft Azure",
            Self::Okta => "Okta",
            Self::Gitlab => "GitLab",
            Self::Twitch => "Twitch",
            Self::Discord => "Discord",
        }
    }

    const fn env_keys(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Google => (
                "GOOGLE_APP_ID",
                "GOOGLE_APP_SECRET",
                "GOOGLE_AUTO_REGISTER",
                "GOOGLE_AUTO_CONFIRM_EMAIL",
            ),
            Self::Github => (
                "GITHUB_APP_ID",
                "GITHUB_APP_SECRET",
                "GITHUB_AUTO_REGISTER",
                "GITHUB_AUTO_CONFIRM_EMAIL",
            ),
            Self::Facebook => (
                "FACEBOOK_APP_ID",
                "FACEBOOK_APP_SECRET",
                "FACEBOOK_AUTO_REGISTER",
                "FACEBOOK_AUTO_CONFIRM_EMAIL",
            ),
            Self::Slack => (
                "SLACK_APP_ID",
                "SLACK_APP_SECRET",
                "SLACK_AUTO_REGISTER",
                "SLACK_AUTO_CONFIRM_EMAIL",
            ),
            Self::Twitter => (
                "TWITTER_APP_ID",
                "TWITTER_APP_SECRET",
                "TWITTER_AUTO_REGISTER",
                "TWITTER_AUTO_CONFIRM_EMAIL",
            ),
            Self::Azure => (
                "AZURE_APP_ID",
                "AZURE_APP_SECRET",
                "AZURE_AUTO_REGISTER",
                "AZURE_AUTO_CONFIRM_EMAIL",
            ),
            Self::Okta => (
                "OKTA_APP_ID",
                "OKTA_APP_SECRET",
                "OKTA_AUTO_REGISTER",
                "OKTA_AUTO_CONFIRM_EMAIL",
            ),
            Self::Gitlab => (
                "GITLAB_APP_ID",
                "GITLAB_APP_SECRET",
                "GITLAB_AUTO_REGISTER",
                "GITLAB_AUTO_CONFIRM_EMAIL",
            ),
            Self::Twitch => (
                "TWITCH_APP_ID",
                "TWITCH_APP_SECRET",
                "TWITCH_AUTO_REGISTER",
                "TWITCH_AUTO_CONFIRM_EMAIL",
            ),
            Self::Discord => (
                "DISCORD_APP_ID",
                "DISCORD_APP_SECRET",
                "DISCORD_AUTO_REGISTER",
                "DISCORD_AUTO_CONFIRM_EMAIL",
            ),
        }
    }
}

/// Configuration for a single Socialite provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SocialDriverConfig {
    /// Driver identifier.
    pub driver: SocialDriver,
    /// Presentational driver name.
    pub name: &'static str,
    /// Client ID (`<P>_APP_ID`), `None` if unset or PHP-falsy.
    pub client_id: Option<String>,
    /// Client secret (`<P>_APP_SECRET`), redacted in `Debug`.
    pub client_secret: Option<SecretString>,
    /// Fixed redirect URI `<APP_URL>/login/service/<driver>/callback`.
    pub redirect_uri: Url,
    /// Whether unknown accounts auto-register on login callback (`<P>_AUTO_REGISTER`).
    pub auto_register: bool,
    /// Whether verified emails auto-confirm on registration (`<P>_AUTO_CONFIRM_EMAIL`).
    pub auto_confirm_email: bool,
    /// True when `client_id`, `client_secret`, and `APP_URL` are all configured and PHP-truthy.
    pub active: bool,
}

/// Parsed configuration for all 10 Socialite drivers plus driver-specific extras.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SocialConfig {
    drivers: [SocialDriverConfig; 10],
    github_allowed_orgs: Vec<Organization>,
    github_login_only: bool,
    github_org_recheck_minutes: u64,
    /// `GOOGLE_SELECT_ACCOUNT`: sends `prompt=select_account` to Google.
    pub google_select_account: bool,
    /// `AZURE_TENANT`: optional Azure tenant identifier.
    pub azure_tenant: Option<String>,
    /// `OKTA_BASE_URL`: base URL for Okta organization.
    pub okta_base_url: Option<Url>,
    /// `GITLAB_BASE_URI`: base URI for self-hosted GitLab instances.
    pub gitlab_base_uri: Option<Url>,
}

impl SocialConfig {
    pub(crate) fn parse<'a>(
        get: impl Fn(&str) -> Option<&'a str>,
        app_url: &Url,
    ) -> Result<Self, ConfigError> {
        let app_url_configured = enabled_setting(get("APP_URL").map(str::trim)).is_some();
        let mut parsed = Vec::with_capacity(SocialDriver::ALL.len());
        for driver in SocialDriver::ALL {
            let (id_key, secret_key, auto_reg_key, auto_confirm_key) = driver.env_keys();
            let client_id = enabled_setting(get(id_key).map(str::trim)).map(str::to_owned);
            let client_secret = enabled_setting(get(secret_key)).map(SecretString::new);
            let auto_register = bool_setting(get(auto_reg_key), auto_reg_key, false)?;
            let auto_confirm_email = bool_setting(get(auto_confirm_key), auto_confirm_key, false)?;
            let mut redirect_uri = app_url.clone();
            redirect_uri
                .path_segments_mut()
                .map_err(|()| ConfigError::Invalid("APP_URL"))?
                .pop_if_empty()
                .extend(["login", "service", driver.as_str(), "callback"]);
            let active = app_url_configured && client_id.is_some() && client_secret.is_some();
            parsed.push(SocialDriverConfig {
                driver,
                name: driver.display_name(),
                client_id,
                client_secret,
                redirect_uri,
                auto_register,
                auto_confirm_email,
                active,
            });
        }
        let drivers: [SocialDriverConfig; 10] = parsed
            .try_into()
            .map_err(|_| ConfigError::Invalid("SOCIAL_DRIVERS"))?;

        let github_allowed_orgs = get("GITHUB_ALLOWED_ORGS")
            .map(Organization::parse_list)
            .transpose()
            .map_err(|_| ConfigError::Invalid("GITHUB_ALLOWED_ORGS"))?
            .unwrap_or_default();
        let github_login_only = bool_setting(get("GITHUB_LOGIN_ONLY"), "GITHUB_LOGIN_ONLY", false)?;
        let github_org_recheck_minutes = match get("GITHUB_ORG_RECHECK_MINUTES") {
            Some(raw) => Some(raw.trim())
                .filter(|raw| !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|raw| raw.parse::<u64>().ok())
                .filter(|value| (5..=10080).contains(value))
                .ok_or(ConfigError::Invalid("GITHUB_ORG_RECHECK_MINUTES"))?,
            None => 480,
        };
        let github_active = drivers[SocialDriver::Github as usize].active;
        if !github_allowed_orgs.is_empty() && !github_active {
            return Err(ConfigError::Invalid(
                "GITHUB_ALLOWED_ORGS (requires the GitHub driver)",
            ));
        }
        if github_login_only
            && (!github_active
                || drivers
                    .iter()
                    .any(|d| d.active && d.driver != SocialDriver::Github))
        {
            return Err(ConfigError::Invalid(
                "GITHUB_LOGIN_ONLY (requires GitHub as the only social driver)",
            ));
        }

        let google_select_account =
            bool_setting(get("GOOGLE_SELECT_ACCOUNT"), "GOOGLE_SELECT_ACCOUNT", false)?;
        let azure_tenant = enabled_setting(get("AZURE_TENANT").map(str::trim)).map(str::to_owned);
        let okta_base_url = match enabled_setting(get("OKTA_BASE_URL").map(str::trim)) {
            Some(raw) => Some(parse_http_url(raw, "OKTA_BASE_URL", false)?),
            None => None,
        };
        let gitlab_base_uri = match enabled_setting(get("GITLAB_BASE_URI").map(str::trim)) {
            Some(raw) => Some(parse_http_url(raw, "GITLAB_BASE_URI", false)?),
            None => None,
        };

        Ok(Self {
            drivers,
            github_allowed_orgs,
            github_login_only,
            github_org_recheck_minutes,
            google_select_account,
            azure_tenant,
            okta_base_url,
            gitlab_base_uri,
        })
    }

    /// Allowed GitHub organizations in check order. An empty slice disables the gate.
    ///
    /// ```
    /// let cfg = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
    /// assert!(cfg.social().github_allowed_orgs().is_empty());
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn github_allowed_orgs(&self) -> &[Organization] {
        &self.github_allowed_orgs
    }

    /// Whether GitHub is configured as the only interactive sign-in provider.
    ///
    /// ```
    /// let cfg = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
    /// assert!(!cfg.social().github_login_only());
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn github_login_only(&self) -> bool {
        self.github_login_only
    }

    /// Maximum age of organization-backed browser authentication, in minutes.
    ///
    /// ```
    /// let cfg = oxshelf_core::config::OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
    /// assert_eq!(cfg.social().github_org_recheck_minutes(), 480);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn github_org_recheck_minutes(&self) -> u64 {
        self.github_org_recheck_minutes
    }

    /// Returns configuration for a specific driver.
    pub fn driver(&self, driver: SocialDriver) -> &SocialDriverConfig {
        &self.drivers[driver as usize]
    }

    /// Looks up a driver by name (trimmed and ASCII-lowercased).
    pub fn driver_by_name(&self, name: &str) -> Option<&SocialDriverConfig> {
        SocialDriver::parse(name).map(|driver| self.driver(driver))
    }

    /// Returns all active drivers in `SocialDriverManager::$validDrivers` order.
    pub fn active_drivers(&self) -> Vec<&SocialDriverConfig> {
        self.drivers.iter().filter(|d| d.active).collect()
    }

    /// Returns `true` if at least one Socialite driver is active.
    pub fn has_active_drivers(&self) -> bool {
        self.drivers.iter().any(|d| d.active)
    }
}

fn split_pipe(value: &str) -> Vec<String> {
    value.split('|').map(str::to_owned).collect()
}

fn parse_http_url(raw: &str, key: &'static str, require_https: bool) -> Result<Url, ConfigError> {
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) || raw.contains('\\') {
        return Err(ConfigError::Invalid(key));
    }
    let url = Url::parse(raw).map_err(|_| ConfigError::Invalid(key))?;
    let scheme_ok = if require_https {
        url.scheme() == "https"
    } else {
        matches!(url.scheme(), "http" | "https")
    };
    if !scheme_ok
        || !raw
            .split_once("://")
            .is_some_and(|(_, rest)| !rest.starts_with('/'))
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ConfigError::Invalid(key));
    }
    Ok(url)
}
