//! Enterprise LDAP authentication, connection configuration, full-byte filter escaping,
//! recursive group resolution, and binary-redacted debug dumps (`M5c`, ADR 0009 §7).

use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use laravel_rust_ldap_core::{
    AttributeValue, DistinguishedName, GroupLookupStrategy, GroupQueryOptions, LdapClient,
    LdapConnectionConfig, LdapEntry, LdapError, LdapTransport, QueryBuilder, SearchScope, TlsMode,
    render_user_filter_hex,
};
use serde_json::{Map, Value, json};

use crate::config::LdapConfig;

/// Maximum recursion depth for LDAP `memberOf` group traversal (ADR 0009 §7 / T22).
pub const LDAP_MAX_GROUP_DEPTH: usize = 32;

/// Maximum number of group entries traversed for a single user login (ADR 0009 §7 / T22).
pub const LDAP_MAX_GROUPS: usize = 1024;

/// Maximum raw byte size accepted for an LDAP thumbnail avatar attribute (1 MiB, ADR 0009 §7).
pub const LDAP_MAX_THUMBNAIL_BYTES: usize = 1024 * 1024;

/// Maximum total bytes read from `LDAP_TLS_CA_CERT` (file or directory).
const LDAP_MAX_CA_CERT_BYTES: u64 = 4 * 1024 * 1024;

const PEM_CERT_MARKER: &str = "-----BEGIN CERTIFICATE-----";

/// Strips BookStack's `BIN;` attribute prefix, returning `(wire_name, is_binary)`.
#[must_use]
pub fn strip_bin_prefix(attr: &str) -> (&str, bool) {
    match attr.strip_prefix("BIN;") {
        Some(stripped) => (stripped, true),
        None => (attr, false),
    }
}

/// Canonicalizes `path` and loads PEM CA certificates from either a regular file or every
/// PEM certificate file in a directory (supporting `c_rehash`-style directories).
pub fn load_tls_ca_cert_pem(path: &Path) -> Result<String, LdapError> {
    let canonical = fs::canonicalize(path).map_err(|_| {
        LdapError::Tls("LDAP_TLS_CA_CERT path could not be resolved to an existing location".to_owned())
    })?;
    let meta = fs::metadata(&canonical)
        .map_err(|_| LdapError::Tls("LDAP_TLS_CA_CERT metadata could not be read".to_owned()))?;

    if meta.is_file() {
        let pem = read_bounded_utf8(&canonical, LDAP_MAX_CA_CERT_BYTES)?;
        if !pem.contains(PEM_CERT_MARKER) {
            return Err(LdapError::Tls(
                "LDAP_TLS_CA_CERT file contained no PEM certificates".to_owned(),
            ));
        }
        return Ok(pem);
    }

    if meta.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&canonical)
            .map_err(|_| LdapError::Tls("LDAP_TLS_CA_CERT directory could not be read".to_owned()))?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|_| LdapError::Tls("LDAP_TLS_CA_CERT directory entry could not be read".to_owned()))?
            .into_iter()
            .map(|entry| entry.path())
            .collect();
        entries.sort();

        let mut seen_targets = HashSet::new();
        let mut combined = String::new();
        let mut remaining = LDAP_MAX_CA_CERT_BYTES;

        for entry_path in entries {
            let Ok(target) = fs::canonicalize(&entry_path) else {
                continue;
            };
            let Ok(target_meta) = fs::metadata(&target) else {
                continue;
            };
            if !target_meta.is_file() || !seen_targets.insert(target.clone()) {
                continue;
            }
            let Ok(content) = read_bounded_utf8(&target, remaining) else {
                continue;
            };
            if content.contains(PEM_CERT_MARKER) {
                remaining = remaining.saturating_sub(content.len() as u64);
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&content);
            }
        }

        if combined.is_empty() {
            return Err(LdapError::Tls(
                "LDAP_TLS_CA_CERT directory contained no PEM certificates".to_owned(),
            ));
        }
        return Ok(combined);
    }

    Err(LdapError::Tls(
        "LDAP_TLS_CA_CERT path must be a regular file or directory".to_owned(),
    ))
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Result<String, LdapError> {
    let file =
        File::open(path).map_err(|_| LdapError::Tls("failed to open LDAP_TLS_CA_CERT file".to_owned()))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| LdapError::Tls("failed to read LDAP_TLS_CA_CERT file".to_owned()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(LdapError::Tls(
            "LDAP_TLS_CA_CERT exceeded maximum allowed PEM size".to_owned(),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| LdapError::Tls("LDAP_TLS_CA_CERT file is not valid UTF-8".to_owned()))
}

/// Translates OxShelf's [`LdapConfig`] into a validated [`LdapConnectionConfig`].
///
/// Enforces:
/// - `LDAP_SERVER` and `LDAP_BASE_DN` required.
/// - `ldaps://` implicit TLS, mandatory `LDAP_START_TLS` on `ldap://` (rejects `ldaps://` +
///   `LDAP_START_TLS=true`), canonicalized `LDAP_TLS_CA_CERT` file or directory, opt-in
///   `LDAP_TLS_INSECURE`, `LDAP_FOLLOW_REFERRALS` default `false`, and `LDAP_VERSION` honored.
/// - System bind with `LDAP_DN` + `LDAP_PASS`, anonymous bind only when BOTH are unset, and
///   fail-closed errors on an orphan password or a DN without a password.
pub fn build_ldap_connection_config(ldap: &LdapConfig) -> Result<LdapConnectionConfig, LdapError> {
    let server = ldap
        .server
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LdapError::Configuration("LDAP_SERVER is not configured".to_owned()))?;
    let base_dn = ldap
        .base_dn
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LdapError::Configuration("LDAP_BASE_DN is not configured".to_owned()))?;

    let tls_mode = if server.starts_with("ldaps://") {
        if ldap.start_tls {
            return Err(LdapError::Configuration(
                "LDAP_START_TLS cannot be combined with an ldaps:// server URL".to_owned(),
            ));
        }
        TlsMode::Ldaps
    } else if ldap.start_tls {
        TlsMode::StartTls
    } else {
        return Err(LdapError::Configuration(
            "plaintext ldap:// connections are not allowed; use ldaps:// or enable LDAP_START_TLS=true"
                .to_owned(),
        ));
    };

    let mut conn = LdapConnectionConfig::new(server)
        .with_tls_mode(tls_mode)
        .with_base_dn(base_dn);
    conn.version = ldap.version.unwrap_or(3);
    conn.follow_referrals = ldap.follow_referrals;
    conn.allow_invalid_certs_for_testing = ldap.tls_insecure;

    match (&ldap.dn, &ldap.pass) {
        (Some(dn), Some(pass)) => {
            if dn.trim().is_empty() {
                return Err(LdapError::Configuration(
                    "LDAP_DN must not be empty when LDAP_PASS is set".to_owned(),
                ));
            }
            if pass.expose().is_empty() {
                return Err(LdapError::PasswordRequired);
            }
            conn = conn.with_bind_credentials(dn.clone(), pass.expose().to_owned());
        }
        (Some(_), None) => {
            return Err(LdapError::PasswordRequired);
        }
        (None, Some(_)) => {
            return Err(LdapError::Configuration(
                "LDAP_PASS is set without LDAP_DN".to_owned(),
            ));
        }
        (None, None) => {}
    }

    if let Some(ref ca_path) = ldap.tls_ca_cert {
        let pem = load_tls_ca_cert_pem(ca_path)?;
        conn = conn.with_tls_ca_cert_pem(pem);
    }

    conn.validate()?;
    Ok(conn)
}

/// Builds an [`LdapClient`] from [`LdapConfig`] using either the production pure-Rust
/// `ldap3` + `rustls` transport or an injected test [`LdapTransport`].
pub fn build_ldap_client(
    ldap: &LdapConfig,
    custom_transport: Option<Arc<dyn LdapTransport>>,
) -> Result<LdapClient, LdapError> {
    let conn = build_ldap_connection_config(ldap)?;
    match custom_transport {
        Some(transport) => LdapClient::with_transport(conn, transport),
        None => LdapClient::new(conn),
    }
}

/// Computes the deduplicated list of LDAP attributes to request on the wire for user lookup,
/// stripping BookStack's `BIN;` prefix from every attribute name.
#[must_use]
pub fn requested_user_attributes(ldap: &LdapConfig) -> Vec<String> {
    let mut attrs = Vec::new();
    let mut seen = BTreeSet::new();

    let mut push = |raw: &str| {
        let (wire, _) = strip_bin_prefix(raw.trim());
        let wire = wire.trim();
        if !wire.is_empty() && seen.insert(wire.to_ascii_lowercase()) {
            attrs.push(wire.to_owned());
        }
    };

    push("cn");
    push("dn");
    push(&ldap.id_attribute);
    push(&ldap.email_attribute);
    for part in &ldap.display_name_attributes {
        push(part);
    }
    if ldap.user_to_groups || ldap.dump_user_groups {
        push(&ldap.group_attribute);
    }
    if let Some(ref thumb) = ldap.thumbnail_attribute {
        push(thumb);
    }

    attrs
}

/// Parsed user details extracted from a verified LDAP search entry.
#[derive(Clone, Eq, PartialEq)]
pub struct LdapUserDetails {
    /// External authentication ID (`LDAP_ID_ATTRIBUTE`, hex-encoded if `BIN;`-prefixed,
    /// falling back to `dn`).
    pub uid: String,
    /// Display name (joined non-empty `LDAP_DISPLAY_NAME_ATTRIBUTE` parts, falling back to `cn`,
    /// then the first RDN value of `dn`, then `dn`).
    pub name: String,
    /// Server-returned Distinguished Name.
    pub dn: String,
    /// Optional email from `LDAP_EMAIL_ATTRIBUTE`.
    pub email: Option<String>,
    /// Optional raw thumbnail bytes from `LDAP_THUMBNAIL_ATTRIBUTE` (redacted in `Debug`).
    pub avatar: Option<Vec<u8>>,
}

impl fmt::Debug for LdapUserDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LdapUserDetails")
            .field("uid", &self.uid)
            .field("name", &self.name)
            .field("dn", &"[REDACTED]")
            .field("has_email", &self.email.is_some())
            .field("avatar_bytes", &self.avatar.as_ref().map(Vec::len))
            .finish()
    }
}

/// Extracts [`LdapUserDetails`] from a directory entry using BookStack's attribute mapping rules.
#[must_use]
pub fn extract_user_details(entry: &LdapEntry, ldap: &LdapConfig) -> LdapUserDetails {
    let dn = entry.dn().to_owned();

    let uid = entry
        .get_property(&ldap.id_attribute)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| dn.clone());

    let default_name = entry
        .get_first("cn")
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            DistinguishedName::new(&dn)
                .first_value()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| dn.clone());

    let mut name_parts = Vec::new();
    for attr in &ldap.display_name_attributes {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(value) = entry.get_property(trimmed).filter(|v| !v.is_empty()) {
            name_parts.push(value);
        }
    }
    let name = if name_parts.is_empty() {
        default_name
    } else {
        name_parts.join(" ")
    };

    let email = entry
        .get_property(&ldap.email_attribute)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let avatar = ldap
        .thumbnail_attribute
        .as_deref()
        .map(|attr| strip_bin_prefix(attr.trim()).0)
        .filter(|attr| !attr.is_empty())
        .and_then(|attr| entry.get_binary_first(attr))
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| bytes.to_vec());

    LdapUserDetails {
        uid,
        name,
        dn,
        email,
        avatar,
    }
}

/// Five-stage LDAP group resolution trace matching BookStack `LdapService::getUserGroups`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LdapGroupTrace {
    /// Stage 2: deduplicated raw group DNs directly present on the user's `LDAP_GROUP_ATTRIBUTE`.
    pub direct_user_groups: Vec<String>,
    /// Stage 3: direct group DNs that parse as valid non-empty DNs.
    pub filtered_user_groups: Vec<String>,
    /// Stage 4: all group DNs discovered after bounded recursive traversal (max depth 32, max 1024).
    pub recursive_user_groups: Vec<String>,
    /// Stage 5: deduplicated first RDN values (human-readable group names).
    pub resulting_group_names: Vec<String>,
}

impl LdapGroupTrace {
    /// Serializes the five-stage group trace JSON for `LDAP_DUMP_USER_GROUPS`, redacting binary
    /// attributes in `details_from_ldap` to byte lengths.
    #[must_use]
    pub fn to_dump_json(&self, entry: &LdapEntry, ldap: &LdapConfig) -> Value {
        json!({
            "details_from_ldap": sanitize_entry_for_dump(entry, ldap),
            "parsed_direct_user_groups": self.direct_user_groups,
            "parsed_filtered_user_groups": self.filtered_user_groups,
            "parsed_recursive_user_groups": self.recursive_user_groups,
            "parsed_resulting_group_names": self.resulting_group_names,
        })
    }
}

/// Resolves recursive LDAP group memberships under BookStack semantics with OxShelf bounds
/// (max depth 32, max groups 1024, cycle-safe, first RDN value per DN, deduplicated).
pub async fn resolve_user_groups(
    client: &LdapClient,
    entry: &LdapEntry,
    ldap: &LdapConfig,
) -> Result<LdapGroupTrace, LdapError> {
    let (group_attr, _) = strip_bin_prefix(ldap.group_attribute.trim());
    let group_attr = group_attr.trim();
    if group_attr.is_empty() {
        return Ok(LdapGroupTrace::default());
    }

    let mut direct_user_groups = Vec::new();
    let mut seen_direct = HashSet::new();
    for raw in entry.get_all(group_attr) {
        if seen_direct.insert(raw.to_owned()) {
            direct_user_groups.push(raw.to_owned());
        }
    }

    let filtered_user_groups: Vec<String> = direct_user_groups
        .iter()
        .filter(|raw| {
            !raw.contains('\0')
                && DistinguishedName::new(raw)
                    .first_value()
                    .is_some_and(|v| !v.is_empty())
        })
        .cloned()
        .collect();

    let options = GroupQueryOptions {
        strategy: GroupLookupStrategy::MemberOf {
            attribute: group_attr.to_owned(),
            recursive: true,
            max_depth: LDAP_MAX_GROUP_DEPTH,
        },
        max_groups: LDAP_MAX_GROUPS,
    };

    let resolved = client.user_groups(entry, &options).await?;
    Ok(LdapGroupTrace {
        direct_user_groups,
        filtered_user_groups,
        recursive_user_groups: resolved.dns,
        resulting_group_names: resolved.names,
    })
}

/// Builds a sanitized JSON representation of `entry` for debug dumps.
///
/// Any [`AttributeValue::Binary`] value — as well as any value of a `BIN;`-prefixed configured
/// attribute or `LDAP_THUMBNAIL_ATTRIBUTE` — is rendered as `"<N bytes>"`, never raw bytes.
#[must_use]
pub fn sanitize_entry_for_dump(entry: &LdapEntry, ldap: &LdapConfig) -> Value {
    let mut binary_attr_names = BTreeSet::new();
    if let (wire, true) = strip_bin_prefix(ldap.id_attribute.trim()) {
        binary_attr_names.insert(wire.to_ascii_lowercase());
    }
    if let (wire, true) = strip_bin_prefix(ldap.email_attribute.trim()) {
        binary_attr_names.insert(wire.to_ascii_lowercase());
    }
    for part in &ldap.display_name_attributes {
        if let (wire, true) = strip_bin_prefix(part.trim()) {
            binary_attr_names.insert(wire.to_ascii_lowercase());
        }
    }
    if let Some(ref thumb) = ldap.thumbnail_attribute {
        let (wire, _) = strip_bin_prefix(thumb.trim());
        if !wire.is_empty() {
            binary_attr_names.insert(wire.to_ascii_lowercase());
        }
    }

    let mut map = Map::new();
    map.insert("dn".to_owned(), json!(entry.dn()));
    for (attr_name, values) in entry.attributes() {
        let force_binary = binary_attr_names.contains(&attr_name.to_ascii_lowercase());
        let formatted: Vec<Value> = values
            .iter()
            .map(|val| match val {
                AttributeValue::Binary(bytes) => json!(format!("<{} bytes>", bytes.len())),
                AttributeValue::Text(text) if force_binary => json!(format!("<{} bytes>", text.len())),
                AttributeValue::Text(text) => json!(text),
                _ => json!(format!("<{} bytes>", val.as_bytes().len())),
            })
            .collect();
        map.insert(attr_name.clone(), Value::Array(formatted));
    }
    Value::Object(map)
}

/// Builds the JSON payload returned when `LDAP_DUMP_USER_DETAILS=true`.
#[must_use]
pub fn build_user_details_dump(entry: &LdapEntry, details: &LdapUserDetails, ldap: &LdapConfig) -> Value {
    json!({
        "details_from_ldap": sanitize_entry_for_dump(entry, ldap),
        "details_bookstack_parsed": {
            "uid": details.uid,
            "name": details.name,
            "dn": details.dn,
            "email": details.email,
            "avatar": details.avatar.as_ref().map(|bytes| format!("<{} bytes>", bytes.len())),
        },
    })
}

/// High-level LDAP directory authentication helper matching ADR 0009 §7.
pub struct LdapService;

impl LdapService {
    /// Authenticates `username` and `password` against the configured LDAP directory:
    ///
    /// 1. Rejects empty/whitespace-only or NUL-containing `username` or `password` **before**
    ///    any network call or bind (RFC 4513 §5.1.2 guard + ADR 0009 §7).
    /// 2. Escapes `{user}` / `${user}` via full-byte hex escaping matching PHP
    ///    `ldap_escape($value, '', 0)`.
    /// 3. Performs system bind (or anonymous when both `LDAP_DN` and `LDAP_PASS` are unset),
    ///    subtree search under `LDAP_BASE_DN` with single-match enforcement (fail closed on
    ///    `> 1` match or `sizeLimitExceeded`), user bind with the **server-returned** `dn`,
    ///    and re-binds as the service account so the connection is never left user-bound.
    pub async fn authenticate(
        client: &LdapClient,
        ldap: &LdapConfig,
        username: &str,
        password: &str,
    ) -> Result<Option<LdapEntry>, LdapError> {
        if username.trim().is_empty() || username.contains('\0') {
            return Err(LdapError::UsernameRequired);
        }
        if password.trim().is_empty() || password.contains('\0') {
            return Err(LdapError::PasswordRequired);
        }

        let base_dn = ldap
            .base_dn
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| LdapError::Configuration("LDAP_BASE_DN is not configured".to_owned()))?;

        let filter = render_user_filter_hex(&ldap.user_filter, username)?;
        let attrs = requested_user_attributes(ldap);
        let query = QueryBuilder::new()
            .base_dn(base_dn)
            .scope(SearchScope::Subtree)
            .select(attrs)
            .raw_filter(filter)?;

        client.authenticate_query(&query, password).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OxShelfConfig;
    use laravel_rust_ldap_core::MockTransport;

    #[test]
    fn connection_config_enforces_tls_bind_and_version_invariants() -> Result<(), Box<dyn std::error::Error>>
    {
        // Anonymous bind allowed only when both LDAP_DN and LDAP_PASS are unset;
        // bare ldap:// defaults to mandatory StartTLS.
        let anon = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldap.example.test:389"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
        ])?;
        let conn = build_ldap_connection_config(anon.ldap())?;
        assert_eq!(conn.tls_mode, TlsMode::StartTls);
        assert!(conn.bind_dn.is_none() && conn.bind_password.is_none());
        assert!(!conn.follow_referrals);

        // Plaintext ldap:// with LDAP_START_TLS=false is rejected (no cleartext binds).
        let plaintext = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldap://ldap.example.test:389"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
            ("LDAP_START_TLS", "false"),
        ])?;
        assert!(matches!(
            build_ldap_connection_config(plaintext.ldap()),
            Err(LdapError::Configuration(_))
        ));

        // Orphan password fails closed.
        let orphan_pass = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldap.example.test"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
            ("LDAP_PASS", "orphan-secret"),
        ])?;
        assert!(matches!(
            build_ldap_connection_config(orphan_pass.ldap()),
            Err(LdapError::Configuration(_))
        ));

        // DN without password fails closed.
        let missing_pass = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldap.example.test"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
            ("LDAP_DN", "cn=svc,dc=example,dc=test"),
        ])?;
        assert!(matches!(
            build_ldap_connection_config(missing_pass.ldap()),
            Err(LdapError::PasswordRequired)
        ));

        // ldaps:// sets implicit TLS; combining with LDAP_START_TLS fails closed.
        let ldaps = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldaps://ldap.example.test:636"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
        ])?;
        assert_eq!(
            build_ldap_connection_config(ldaps.ldap())?.tls_mode,
            TlsMode::Ldaps
        );

        let ldaps_starttls = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldaps://ldap.example.test:636"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
            ("LDAP_START_TLS", "true"),
        ])?;
        assert!(matches!(
            build_ldap_connection_config(ldaps_starttls.ldap()),
            Err(LdapError::Configuration(_))
        ));

        // LDAP_VERSION=2 is rejected by LDAPv3-only client validation.
        let v2 = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldap.example.test"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
            ("LDAP_VERSION", "2"),
        ])?;
        assert!(matches!(
            build_ldap_connection_config(v2.ldap()),
            Err(LdapError::Configuration(_))
        ));
        Ok(())
    }

    #[test]
    fn requested_attributes_strip_bin_prefix_and_deduplicate() -> Result<(), Box<dyn std::error::Error>> {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_ID_ATTRIBUTE", "BIN;objectGUID"),
            ("LDAP_EMAIL_ATTRIBUTE", "mail"),
            ("LDAP_DISPLAY_NAME_ATTRIBUTE", "givenName|sn|cn"),
            ("LDAP_USER_TO_GROUPS", "true"),
            ("LDAP_GROUP_ATTRIBUTE", "memberOf"),
            ("LDAP_THUMBNAIL_ATTRIBUTE", "BIN;thumbnailPhoto"),
        ])?;
        let attrs = requested_user_attributes(cfg.ldap());
        assert_eq!(
            attrs,
            vec![
                "cn",
                "dn",
                "objectGUID",
                "mail",
                "givenName",
                "sn",
                "memberOf",
                "thumbnailPhoto"
            ]
        );
        Ok(())
    }

    #[test]
    fn extract_details_and_dump_redact_binary_attributes() -> Result<(), Box<dyn std::error::Error>> {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_ID_ATTRIBUTE", "BIN;objectGUID"),
            ("LDAP_EMAIL_ATTRIBUTE", "mail"),
            ("LDAP_DISPLAY_NAME_ATTRIBUTE", "givenName|sn"),
            ("LDAP_THUMBNAIL_ATTRIBUTE", "thumbnailPhoto"),
        ])?;
        let entry = LdapEntry::new(r"cn=Doe\, Ada,ou=Users,dc=example,dc=test")
            .with_binary_attr("objectGUID", [vec![0xde, 0xad, 0xbe, 0xef]])
            .with_attr("givenName", ["Ada"])
            .with_attr("sn", ["Lovelace"])
            .with_attr("mail", ["ada@example.test"])
            .with_binary_attr("thumbnailPhoto", [vec![0xff, 0xd8, 0xff, 0xe0, 0x00]]);

        let details = extract_user_details(&entry, cfg.ldap());
        assert_eq!(details.uid, "deadbeef");
        assert_eq!(details.name, "Ada Lovelace");
        assert_eq!(details.email.as_deref(), Some("ada@example.test"));
        assert_eq!(
            details.avatar.as_deref(),
            Some(&[0xff, 0xd8, 0xff, 0xe0, 0x00][..])
        );

        let dump = build_user_details_dump(&entry, &details, cfg.ldap());
        assert_eq!(dump["details_from_ldap"]["objectguid"][0], json!("<4 bytes>"));
        assert_eq!(dump["details_from_ldap"]["thumbnailphoto"][0], json!("<5 bytes>"));
        assert_eq!(dump["details_bookstack_parsed"]["uid"], json!("deadbeef"));
        assert_eq!(dump["details_bookstack_parsed"]["avatar"], json!("<5 bytes>"));

        // Fallback name chain: missing display attrs + missing cn -> first RDN value.
        let minimal = LdapEntry::new(r"cn=Grace\, Hopper,ou=Users,dc=example,dc=test");
        let min_details = extract_user_details(&minimal, cfg.ldap());
        assert_eq!(min_details.uid, r"cn=Grace\, Hopper,ou=Users,dc=example,dc=test");
        assert_eq!(min_details.name, "Grace, Hopper");
        Ok(())
    }

    #[test]
    fn tls_ca_cert_loads_from_canonical_file_or_directory() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
        let file = dir.path().join("ca.pem");
        fs::write(&file, pem)?;

        assert_eq!(load_tls_ca_cert_pem(&file)?, pem);
        assert!(load_tls_ca_cert_pem(dir.path())?.contains(PEM_CERT_MARKER));
        assert!(load_tls_ca_cert_pem(&dir.path().join("missing.pem")).is_err());

        let empty_dir = tempfile::tempdir()?;
        assert!(load_tls_ca_cert_pem(empty_dir.path()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn authenticate_uses_full_byte_hex_escape_and_rejects_whitespace_passwords()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_SERVER", "ldap.example.test"),
            ("LDAP_BASE_DN", "dc=example,dc=test"),
            ("LDAP_DN", "cn=svc,dc=example,dc=test"),
            ("LDAP_PASS", "svc-pass"),
            ("LDAP_USER_FILTER", "(&(uid=${user}))"),
        ])?;
        let mock = Arc::new(
            MockTransport::new()
                .with_credential("cn=svc,dc=example,dc=test", "svc-pass")
                .with_credential("uid=ada,dc=example,dc=test", "user-pass")
                .with_search_result(
                    r"(&(uid=\61\64\61))",
                    vec![
                        LdapEntry::new("uid=ada,dc=example,dc=test")
                            .with_attr("uid", ["ada"])
                            .with_attr("cn", ["Ada"]),
                    ],
                ),
        );
        let client = build_ldap_client(cfg.ldap(), Some(mock.clone()))?;

        // Whitespace-only password is rejected BEFORE any bind.
        assert!(matches!(
            LdapService::authenticate(&client, cfg.ldap(), "ada", "   \t  ").await,
            Err(LdapError::PasswordRequired)
        ));
        assert!(mock.recorded_binds().is_empty());

        // Valid login binds service -> searches with full-byte hex filter -> binds user -> rebinds service.
        let found = LdapService::authenticate(&client, cfg.ldap(), "ada", "user-pass").await?;
        assert_eq!(
            found.as_ref().map(LdapEntry::dn),
            Some("uid=ada,dc=example,dc=test")
        );
        assert_eq!(mock.recorded_searches()[0].filter, r"(&(uid=\61\64\61))");
        assert_eq!(mock.bound_as().as_deref(), Some("cn=svc,dc=example,dc=test"));
        Ok(())
    }
}
