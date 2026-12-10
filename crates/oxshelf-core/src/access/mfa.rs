//! MFA encrypted storage (`mfa_values`), one-way legacy BookStack reader, backup codes,
//! partial-login/verified session state, and MFA verification rate limiting.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    net::IpAddr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit as AeadKeyInit, Payload},
};
use base64::Engine as _;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
use laravel_rust_google2fa_core::{Algorithm as TotpAlgorithm, Google2Fa};
use rand::{Rng as _, RngExt as _};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::AssertSqlSafe;
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use zeroize::{Zeroize, Zeroizing};

use crate::{DomainError, DomainResult, access::php_trim, config::AppKey, repository::Repository};

/// Maximum serialized/encoded byte length accepted for any `mfa_values.value` envelope (8 KiB).
pub const MAX_MFA_ENVELOPE_BYTES: usize = 8192;

/// Prefix marking forward-only OxShelf v1 AES-256-GCM envelopes in `mfa_values.value`.
pub const OXSHELF_MFA_V1_PREFIX: &str = "oxshelf-mfa:v1:";

/// HKDF domain-separation info string for `mfa_values` v1 encryption keys.
const MFA_HKDF_INFO: &[u8] = b"oxshelf mfa_values v1";

/// HKDF domain-separation info string for session-stored TOTP setup secrets.
const MFA_SETUP_TOTP_HKDF_INFO: &[u8] = b"oxshelf mfa_setup_totp v1";

/// HKDF domain-separation info string for session-stored backup-code setup sets.
const MFA_SETUP_CODES_HKDF_INFO: &[u8] = b"oxshelf mfa_setup_backup_codes v1";

/// Supported BookStack MFA methods (`mfa_values.method`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MfaMethod {
    /// RFC 6238 TOTP authenticator app (`"totp"`).
    Totp,
    /// Single-use recovery codes (`"backup_codes"`).
    BackupCodes,
}

impl MfaMethod {
    /// All supported MFA methods.
    pub const ALL: [Self; 2] = [Self::Totp, Self::BackupCodes];

    /// Database `mfa_values.method` discriminator.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::BackupCodes => "backup_codes",
        }
    }

    /// Activity detail token matching BookStack `MfaTotpController` / `MfaBackupCodesController`.
    pub const fn activity_detail(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::BackupCodes => "backup-codes",
        }
    }

    /// Parses a method discriminator.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "totp" => Some(Self::Totp),
            "backup_codes" => Some(Self::BackupCodes),
            _ => None,
        }
    }
}

/// Format of an encrypted row read from `mfa_values`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MfaRowFormat {
    /// Legacy BookStack Laravel AES-256-CBC + HMAC-SHA256 + PHP-serialized string.
    LegacyLaravel,
    /// Forward-only OxShelf v1 AES-256-GCM + JSON envelope.
    OxShelfV1,
}

/// Typed errors for MFA storage, decryption, and verification. Never embeds secrets.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MfaError {
    /// `APP_KEY` is missing; MFA encryption/decryption cannot proceed.
    #[error("application encryption key is not configured")]
    EncryptionUnavailable,
    /// The stored envelope exceeded the 8 KiB bound.
    #[error("MFA envelope exceeds maximum allowed size")]
    EnvelopeTooLarge,
    /// The stored envelope was malformed (invalid base64, JSON, nonce, or version).
    #[error("MFA envelope is malformed")]
    InvalidEnvelope,
    /// MAC or AEAD authentication tag verification failed.
    #[error("MFA envelope authentication failed")]
    AuthenticationFailed,
    /// Symmetric decryption or PKCS#7 unpadding failed.
    #[error("MFA envelope decryption failed")]
    DecryptionFailed,
    /// Legacy plaintext was not a safe PHP serialized string (`s:<len>:"<bytes>";`).
    #[error("unsupported legacy PHP serialization format")]
    UnsupportedPhpSerialization,
    /// Decrypted MFA payload failed method-specific validation.
    #[error("invalid MFA payload: {0}")]
    InvalidPayload(&'static str),
    /// Concurrent row update conflicted during compare-and-swap.
    #[error("concurrent MFA state update")]
    ConcurrentModification,
    /// The account no longer exists or its security epoch has changed.
    #[error("MFA enrollment session is stale")]
    StaleSession,
    /// Database error.
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    /// Domain error.
    #[error(transparent)]
    Domain(#[from] DomainError),
}

/// Decrypted TOTP enrollment record. Redacted in `Debug` and zeroized on drop.
#[derive(Clone)]
pub struct TotpRecord {
    secret: String,
    /// Highest verified RFC 6238 time step for replay protection, if any.
    pub last_step: Option<u64>,
}

impl TotpRecord {
    /// Creates a validated TOTP record.
    pub fn new(secret: impl Into<String>, last_step: Option<u64>) -> Result<Self, MfaError> {
        let mut secret = secret.into();
        if let Err(err) = validate_totp_secret(&secret) {
            secret.zeroize();
            return Err(err);
        }
        Ok(Self { secret, last_step })
    }

    /// Exposes the RFC 4648 Base32 TOTP secret.
    pub fn secret(&self) -> &str {
        &self.secret
    }
}

impl Drop for TotpRecord {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl fmt::Debug for TotpRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TotpRecord")
            .field("secret", &"[REDACTED]")
            .field("last_step", &self.last_step)
            .finish()
    }
}

impl PartialEq for TotpRecord {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.secret.as_bytes().ct_eq(other.secret.as_bytes())) && self.last_step == other.last_step
    }
}

impl Eq for TotpRecord {}

/// Decrypted backup-codes enrollment record. Redacted in `Debug` and zeroized on drop.
#[derive(Clone)]
pub struct BackupCodesRecord {
    codes: Vec<String>,
}

impl BackupCodesRecord {
    /// Creates a validated backup-codes record.
    pub fn new(mut codes: Vec<String>) -> Result<Self, MfaError> {
        if let Err(err) = validate_backup_codes(&codes) {
            zeroize_codes(&mut codes);
            return Err(err);
        }
        Ok(Self { codes })
    }

    /// Exposes the remaining single-use backup codes.
    pub fn codes(&self) -> &[String] {
        &self.codes
    }
}

impl Drop for BackupCodesRecord {
    fn drop(&mut self) {
        zeroize_codes(&mut self.codes);
    }
}

fn zeroize_codes(codes: &mut Vec<String>) {
    for code in codes.iter_mut() {
        code.zeroize();
    }
    codes.clear();
}

impl fmt::Debug for BackupCodesRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupCodesRecord")
            .field("count", &self.codes.len())
            .field("codes", &"[REDACTED]")
            .finish()
    }
}

impl PartialEq for BackupCodesRecord {
    fn eq(&self, other: &Self) -> bool {
        self.codes.len() == other.codes.len()
            && self
                .codes
                .iter()
                .zip(other.codes.iter())
                .all(|(a, b)| bool::from(a.as_bytes().ct_eq(b.as_bytes())))
    }
}

impl Eq for BackupCodesRecord {}

/// Validates an RFC 4648 Base32 TOTP secret (16..=128 characters, `[A-Z2-7]`).
pub fn validate_totp_secret(secret: &str) -> Result<(), MfaError> {
    if !(16..=128).contains(&secret.len()) || !secret.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'))
    {
        return Err(MfaError::InvalidPayload("invalid Base32 TOTP secret"));
    }
    Ok(())
}

/// Returns `true` when `code` matches BookStack's `^[a-z0-9]{5}-[a-z0-9]{5}$` backup-code shape.
pub fn is_valid_backup_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    bytes.len() == 11
        && bytes[5] == b'-'
        && bytes[..5]
            .iter()
            .chain(bytes[6..].iter())
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Validates a set of at most 16 backup codes.
pub fn validate_backup_codes(codes: &[String]) -> Result<(), MfaError> {
    if codes.len() > BackupCodeService::CODE_COUNT {
        return Err(MfaError::InvalidPayload("too many backup codes"));
    }
    if !codes.iter().all(|code| is_valid_backup_code(code)) {
        return Err(MfaError::InvalidPayload("malformed backup code"));
    }
    Ok(())
}

/// Application-key encrypter supporting one-way legacy Laravel AES-256-CBC+HMAC reads
/// and forward-only OxShelf AES-256-GCM+HKDF writes.
pub struct AppKeyEncrypter<'a> {
    key: &'a AppKey,
}

#[derive(Deserialize)]
struct LaravelEnvelope {
    iv: String,
    value: String,
    mac: String,
    #[serde(default)]
    tag: String,
}

/// Borrowed v1 TOTP plaintext, serialized without copying the secret.
#[derive(Serialize)]
struct OxShelfTotpV1Ref<'a> {
    v: u8,
    secret: &'a str,
    last_step: Option<u64>,
}

/// Owned v1 TOTP plaintext; zeroized on drop.
#[derive(Deserialize)]
struct OxShelfTotpV1 {
    v: u8,
    secret: String,
    last_step: Option<u64>,
}

impl Drop for OxShelfTotpV1 {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// Borrowed v1 backup-codes plaintext, serialized without copying the codes.
#[derive(Serialize)]
struct OxShelfBackupCodesV1Ref<'a> {
    v: u8,
    codes: &'a [String],
}

/// Owned v1 backup-codes plaintext; zeroized on drop.
#[derive(Deserialize)]
struct OxShelfBackupCodesV1 {
    v: u8,
    codes: Vec<String>,
}

impl Drop for OxShelfBackupCodesV1 {
    fn drop(&mut self) {
        zeroize_codes(&mut self.codes);
    }
}

impl<'a> AppKeyEncrypter<'a> {
    /// Creates an encrypter bound to a validated `APP_KEY`.
    pub const fn new(key: &'a AppKey) -> Self {
        Self { key }
    }

    /// Encrypts arbitrary bytes with AES-256-GCM using an HKDF-SHA256 subkey and caller AAD.
    ///
    /// Returns `nonce (12B) || ciphertext || tag (16B)` encoded as unpadded base64url.
    pub fn encrypt_aead(&self, info: &[u8], aad: &[u8], plaintext: &[u8]) -> Result<String, MfaError> {
        let cipher = self.cipher(info)?;

        let mut nonce_bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from(nonce_bytes);

        let ciphertext = cipher
            .encrypt(&nonce, Payload { msg: plaintext, aad })
            .map_err(|_| MfaError::InvalidEnvelope)?;

        let mut combined = Vec::with_capacity(12 + ciphertext.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ciphertext);
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(combined))
    }

    /// Decrypts unpadded base64url `nonce || ciphertext || tag` produced by [Self::encrypt_aead].
    pub fn decrypt_aead(
        &self,
        info: &[u8],
        aad: &[u8],
        encoded: &str,
        max_bytes: usize,
    ) -> Result<Zeroizing<Vec<u8>>, MfaError> {
        if encoded.len() > max_bytes {
            return Err(MfaError::EnvelopeTooLarge);
        }
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| MfaError::InvalidEnvelope)?;
        // Minimum: 12-byte nonce + 16-byte GCM tag.
        if raw.len() < 28 {
            return Err(MfaError::InvalidEnvelope);
        }
        let nonce_bytes: [u8; 12] = raw[..12].try_into().map_err(|_| MfaError::InvalidEnvelope)?;
        let ciphertext = &raw[12..];

        self.cipher(info)?
            .decrypt(&Nonce::from(nonce_bytes), Payload { msg: ciphertext, aad })
            .map(Zeroizing::new)
            .map_err(|_| MfaError::AuthenticationFailed)
    }

    /// Encrypts a TOTP record in OxShelf's forward-only v1 AES-256-GCM envelope.
    pub fn encrypt_totp_v1(&self, user_id: u32, record: &TotpRecord) -> Result<String, MfaError> {
        validate_totp_secret(record.secret())?;
        let json = Zeroizing::new(
            serde_json::to_vec(&OxShelfTotpV1Ref {
                v: 1,
                secret: record.secret(),
                last_step: record.last_step,
            })
            .map_err(|_| MfaError::InvalidEnvelope)?,
        );
        let aad = mfa_aad(user_id, MfaMethod::Totp);
        let encoded = self.encrypt_aead(MFA_HKDF_INFO, aad.as_bytes(), &json)?;
        Ok(format!("{OXSHELF_MFA_V1_PREFIX}{encoded}"))
    }

    /// Encrypts backup codes in OxShelf's forward-only v1 AES-256-GCM envelope, deduplicating
    /// entries so newly written v1 payloads never retain duplicate backup codes.
    pub fn encrypt_backup_codes_v1(
        &self,
        user_id: u32,
        record: &BackupCodesRecord,
    ) -> Result<String, MfaError> {
        validate_backup_codes(record.codes())?;
        let deduped = BackupCodesRecord::new(BackupCodeService::deduplicate(record.codes()))?;
        let json = Zeroizing::new(
            serde_json::to_vec(&OxShelfBackupCodesV1Ref {
                v: 1,
                codes: deduped.codes(),
            })
            .map_err(|_| MfaError::InvalidEnvelope)?,
        );
        let aad = mfa_aad(user_id, MfaMethod::BackupCodes);
        let encoded = self.encrypt_aead(MFA_HKDF_INFO, aad.as_bytes(), &json)?;
        Ok(format!("{OXSHELF_MFA_V1_PREFIX}{encoded}"))
    }

    /// Reads either a legacy BookStack Laravel envelope or an OxShelf v1 envelope for TOTP.
    pub fn decrypt_totp(&self, user_id: u32, stored: &str) -> Result<(TotpRecord, MfaRowFormat), MfaError> {
        if stored.len() > MAX_MFA_ENVELOPE_BYTES {
            return Err(MfaError::EnvelopeTooLarge);
        }
        if let Some(encoded) = stored.strip_prefix(OXSHELF_MFA_V1_PREFIX) {
            let aad = mfa_aad(user_id, MfaMethod::Totp);
            let plaintext =
                self.decrypt_aead(MFA_HKDF_INFO, aad.as_bytes(), encoded, MAX_MFA_ENVELOPE_BYTES)?;
            let mut parsed: OxShelfTotpV1 =
                serde_json::from_slice(&plaintext).map_err(|_| MfaError::InvalidEnvelope)?;
            if parsed.v != 1 {
                return Err(MfaError::InvalidEnvelope);
            }
            let record = TotpRecord::new(std::mem::take(&mut parsed.secret), parsed.last_step)?;
            Ok((record, MfaRowFormat::OxShelfV1))
        } else {
            let mut secret = LegacyMfaReader::new(self.key).read_php_string(stored)?;
            let record = TotpRecord::new(std::mem::take(&mut *secret), None)?;
            Ok((record, MfaRowFormat::LegacyLaravel))
        }
    }

    /// Reads either a legacy BookStack Laravel envelope or an OxShelf v1 envelope for backup codes.
    pub fn decrypt_backup_codes(
        &self,
        user_id: u32,
        stored: &str,
    ) -> Result<(BackupCodesRecord, MfaRowFormat), MfaError> {
        if stored.len() > MAX_MFA_ENVELOPE_BYTES {
            return Err(MfaError::EnvelopeTooLarge);
        }
        if let Some(encoded) = stored.strip_prefix(OXSHELF_MFA_V1_PREFIX) {
            let aad = mfa_aad(user_id, MfaMethod::BackupCodes);
            let plaintext =
                self.decrypt_aead(MFA_HKDF_INFO, aad.as_bytes(), encoded, MAX_MFA_ENVELOPE_BYTES)?;
            let mut parsed: OxShelfBackupCodesV1 =
                serde_json::from_slice(&plaintext).map_err(|_| MfaError::InvalidEnvelope)?;
            if parsed.v != 1 {
                return Err(MfaError::InvalidEnvelope);
            }
            let record = BackupCodesRecord::new(std::mem::take(&mut parsed.codes))?;
            Ok((record, MfaRowFormat::OxShelfV1))
        } else {
            let json_string = LegacyMfaReader::new(self.key).read_php_string(stored)?;
            let codes: Vec<String> = serde_json::from_str(&json_string)
                .map_err(|_| MfaError::InvalidPayload("backup codes JSON invalid"))?;
            // `new` zeroizes `codes` when validation fails.
            let record = BackupCodesRecord::new(codes)?;
            Ok((record, MfaRowFormat::LegacyLaravel))
        }
    }

    /// Encrypts a pending TOTP setup secret for storage in the server-side session,
    /// bound to `user_id` via AEAD associated data.
    pub fn encrypt_setup_totp_secret(&self, user_id: u32, secret: &str) -> Result<String, MfaError> {
        validate_totp_secret(secret)?;
        let aad = format!("setup:{user_id}:totp");
        self.encrypt_aead(MFA_SETUP_TOTP_HKDF_INFO, aad.as_bytes(), secret.as_bytes())
    }

    /// Decrypts a pending TOTP setup secret stored in the server-side session for `user_id`.
    pub fn decrypt_setup_totp_secret(
        &self,
        user_id: u32,
        encoded: &str,
    ) -> Result<Zeroizing<String>, MfaError> {
        let aad = format!("setup:{user_id}:totp");
        let plaintext = self.decrypt_aead(
            MFA_SETUP_TOTP_HKDF_INFO,
            aad.as_bytes(),
            encoded,
            MAX_MFA_ENVELOPE_BYTES,
        )?;
        let secret =
            Zeroizing::new(String::from_utf8(plaintext.to_vec()).map_err(|_| MfaError::InvalidEnvelope)?);
        validate_totp_secret(&secret)?;
        Ok(secret)
    }

    /// Encrypts a pending set of backup codes for storage in the server-side session,
    /// bound to `user_id` via AEAD associated data.
    pub fn encrypt_setup_backup_codes(&self, user_id: u32, codes: &[String]) -> Result<String, MfaError> {
        validate_backup_codes(codes)?;
        let json = Zeroizing::new(serde_json::to_vec(codes).map_err(|_| MfaError::InvalidEnvelope)?);
        let aad = format!("setup:{user_id}:backup_codes");
        self.encrypt_aead(MFA_SETUP_CODES_HKDF_INFO, aad.as_bytes(), &json)
    }

    /// Decrypts a pending set of backup codes stored in the server-side session for `user_id`.
    pub fn decrypt_setup_backup_codes(
        &self,
        user_id: u32,
        encoded: &str,
    ) -> Result<BackupCodesRecord, MfaError> {
        let aad = format!("setup:{user_id}:backup_codes");
        let plaintext = self.decrypt_aead(
            MFA_SETUP_CODES_HKDF_INFO,
            aad.as_bytes(),
            encoded,
            MAX_MFA_ENVELOPE_BYTES,
        )?;
        let codes: Vec<String> = serde_json::from_slice(&plaintext).map_err(|_| MfaError::InvalidEnvelope)?;
        BackupCodesRecord::new(codes)
    }

    /// Builds an AES-256-GCM cipher from an HKDF-SHA256 subkey, zeroizing the subkey copy.
    fn cipher(&self, info: &[u8]) -> Result<Aes256Gcm, MfaError> {
        let hkdf = Hkdf::<Sha256>::new(None, self.key.as_bytes());
        let mut okm = Zeroizing::new([0u8; 32]);
        hkdf.expand(info, okm.as_mut())
            .map_err(|_| MfaError::InvalidEnvelope)?;
        Aes256Gcm::new_from_slice(okm.as_ref()).map_err(|_| MfaError::InvalidEnvelope)
    }
}

fn mfa_aad(user_id: u32, method: MfaMethod) -> String {
    format!("{user_id}:{}", method.as_str())
}

/// One-way legacy BookStack/Laravel `encrypt()` reader.
///
/// Verifies HMAC-SHA256 in constant time before AES-256-CBC decryption and accepts
/// ONLY the safe PHP serialized string grammar `s:<decimal byte length>:"<exact bytes>";`.
pub struct LegacyMfaReader<'a> {
    key: &'a AppKey,
}

impl<'a> LegacyMfaReader<'a> {
    /// Creates a legacy Laravel reader for the given `APP_KEY`.
    pub const fn new(key: &'a AppKey) -> Self {
        Self { key }
    }

    /// Verifies MAC in constant time, decrypts AES-256-CBC with PKCS#7 unpadding,
    /// and returns the raw decrypted plaintext bytes.
    pub fn decrypt_raw(&self, payload_b64: &str) -> Result<Zeroizing<Vec<u8>>, MfaError> {
        if payload_b64.len() > MAX_MFA_ENVELOPE_BYTES {
            return Err(MfaError::EnvelopeTooLarge);
        }
        let json_bytes = base64::engine::general_purpose::STANDARD
            .decode(payload_b64.as_bytes())
            .map_err(|_| MfaError::InvalidEnvelope)?;
        if json_bytes.len() > MAX_MFA_ENVELOPE_BYTES {
            return Err(MfaError::EnvelopeTooLarge);
        }
        let envelope: LaravelEnvelope =
            serde_json::from_slice(&json_bytes).map_err(|_| MfaError::InvalidEnvelope)?;
        if !envelope.tag.is_empty() {
            return Err(MfaError::InvalidEnvelope);
        }
        if envelope.mac.len() != 64 {
            return Err(MfaError::InvalidEnvelope);
        }
        let provided_mac = hex::decode(&envelope.mac).map_err(|_| MfaError::InvalidEnvelope)?;
        if provided_mac.len() != 32 {
            return Err(MfaError::InvalidEnvelope);
        }

        // Encrypt-then-MAC: verify HMAC-SHA256(key, iv_b64 || value_b64) in constant time BEFORE decrypting.
        let mut mac = <Hmac<Sha256> as HmacKeyInit>::new_from_slice(self.key.as_bytes())
            .map_err(|_| MfaError::InvalidEnvelope)?;
        mac.update(envelope.iv.as_bytes());
        mac.update(envelope.value.as_bytes());
        let expected_mac = mac.finalize().into_bytes();
        if !bool::from(expected_mac.as_slice().ct_eq(&provided_mac)) {
            return Err(MfaError::AuthenticationFailed);
        }

        let iv_bytes = base64::engine::general_purpose::STANDARD
            .decode(envelope.iv.as_bytes())
            .map_err(|_| MfaError::InvalidEnvelope)?;
        let iv: [u8; 16] = iv_bytes.try_into().map_err(|_| MfaError::InvalidEnvelope)?;

        // Decrypted in place: the buffer holds plaintext afterwards (and partially on a
        // padding failure), so it is zeroized on every exit path.
        let mut buffer = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(envelope.value.as_bytes())
                .map_err(|_| MfaError::InvalidEnvelope)?,
        );
        if buffer.is_empty() || buffer.len() % 16 != 0 {
            return Err(MfaError::InvalidEnvelope);
        }

        let decryptor = cbc::Decryptor::<aes::Aes256>::new(self.key.as_bytes().into(), &iv.into());
        let plaintext_len = decryptor
            .decrypt_padded::<Pkcs7>(buffer.as_mut_slice())
            .map_err(|_| MfaError::DecryptionFailed)?
            .len();
        buffer.truncate(plaintext_len);
        Ok(buffer)
    }

    /// Decrypts a legacy Laravel payload and parses its safe PHP serialized string.
    pub fn read_php_string(&self, payload_b64: &str) -> Result<Zeroizing<String>, MfaError> {
        let raw = self.decrypt_raw(payload_b64)?;
        parse_php_serialized_string(&raw).map(Zeroizing::new)
    }
}

/// Bounded parser accepting ONLY PHP serialized strings `s:<decimal byte length>:"<exact bytes>";`
/// with zero trailing bytes. Rejects objects (`O:`), custom classes (`C:`), arrays (`a:`),
/// scalars (`i:`, `b:`, `d:`, `N;`), references (`r:`, `R:`), length mismatches, and trailing garbage.
pub fn parse_php_serialized_string(input: &[u8]) -> Result<String, MfaError> {
    if input.len() > MAX_MFA_ENVELOPE_BYTES {
        return Err(MfaError::EnvelopeTooLarge);
    }
    let rest = input
        .strip_prefix(b"s:")
        .ok_or(MfaError::UnsupportedPhpSerialization)?;
    let colon = rest
        .iter()
        .position(|&b| b == b':')
        .ok_or(MfaError::UnsupportedPhpSerialization)?;
    let len_bytes = &rest[..colon];
    if len_bytes.is_empty()
        || !len_bytes.iter().all(u8::is_ascii_digit)
        || (len_bytes.len() > 1 && len_bytes[0] == b'0')
    {
        return Err(MfaError::UnsupportedPhpSerialization);
    }
    let len_str = std::str::from_utf8(len_bytes).map_err(|_| MfaError::UnsupportedPhpSerialization)?;
    let declared_len: usize = len_str
        .parse()
        .map_err(|_| MfaError::UnsupportedPhpSerialization)?;
    if declared_len > MAX_MFA_ENVELOPE_BYTES {
        return Err(MfaError::EnvelopeTooLarge);
    }

    let after_colon = &rest[colon + 1..];
    let after_quote = after_colon
        .strip_prefix(b"\"")
        .ok_or(MfaError::UnsupportedPhpSerialization)?;
    // Must contain exact `declared_len` bytes followed immediately by `";` and nothing else.
    if after_quote.len() != declared_len.saturating_add(2) {
        return Err(MfaError::UnsupportedPhpSerialization);
    }
    if &after_quote[declared_len..] != b"\";" {
        return Err(MfaError::UnsupportedPhpSerialization);
    }
    let payload = &after_quote[..declared_len];
    String::from_utf8(payload.to_vec()).map_err(|_| MfaError::UnsupportedPhpSerialization)
}

/// RFC 6238 TOTP generation, `otpauth://` provisioning URI formatting, and replay-protected
/// verification matching BookStack's `TotpService` (SHA-1, 6 digits, 30 s period, window ±1).
pub struct TotpService;

impl TotpService {
    /// Length of newly generated Base32 secrets (32 characters = 160 bits per RFC 4226 §4).
    pub const SECRET_LENGTH: usize = 32;

    /// Verification window in time steps (±1 step = 90 s total window, matching `google2fa`).
    pub const WINDOW: u64 = 1;

    /// Minimum accepted TOTP code length during form validation.
    pub const MIN_CODE_LEN: usize = 4;

    /// Maximum accepted TOTP code length during form validation.
    pub const MAX_CODE_LEN: usize = 12;

    fn engine() -> Google2Fa {
        // SHA-1, 6 digits, 30 s period, window 1; allow both 32-char new secrets and
        // 16-char (or any 16..=128) legacy BookStack secrets.
        Google2Fa::new()
            .with_algorithm(TotpAlgorithm::Sha1)
            .with_enforce_google_authenticator_compatibility(false)
    }

    /// Generates a fresh 32-character CSPRNG RFC 4648 Base32 secret (160 bits).
    pub fn generate_secret() -> Result<Zeroizing<String>, MfaError> {
        let secret = Google2Fa::new()
            .with_algorithm(TotpAlgorithm::Sha1)
            .generate_secret_key(Self::SECRET_LENGTH)
            .map_err(|_| MfaError::InvalidPayload("failed to generate TOTP secret"))?;
        Ok(Zeroizing::new(secret))
    }

    /// Formats an `otpauth://totp/...` provisioning URI matching `google2fa::getQRCodeUrl`
    /// byte for byte.
    pub fn generate_url(app_name: &str, email: &str, secret: &str) -> Result<String, MfaError> {
        let clean_name: String = app_name.chars().filter(|c| !c.is_control()).collect();
        let clean_email: String = email.chars().filter(|c| !c.is_control()).collect();
        Self::engine()
            .get_qr_code_url(&clean_name, &clean_email, secret)
            .map_err(|_| MfaError::InvalidPayload("failed to build TOTP provisioning URI"))
    }

    /// Verifies `code` against `secret` at the current UTC clock while rejecting any time step
    /// `<= last_step` (constant-time comparison across the ±1 window).
    ///
    /// Returns `Ok(Some(matched_step))` when valid and strictly newer than `last_step`,
    /// or `Ok(None)` when invalid or replayed.
    pub fn verify_code_newer(
        secret: &str,
        code: &str,
        last_step: Option<u64>,
    ) -> Result<Option<u64>, MfaError> {
        Self::engine()
            .verify_key_newer(secret, code, last_step, Some(Self::WINDOW))
            .map_err(|_| MfaError::InvalidPayload("invalid TOTP secret"))
    }

    /// Deterministic version of [`Self::verify_code_newer`] at an explicit Unix timestamp.
    pub fn verify_code_newer_at(
        secret: &str,
        code: &str,
        last_step: Option<u64>,
        unix_secs: u64,
    ) -> Result<Option<u64>, MfaError> {
        Self::engine()
            .verify_key_newer_at(secret, code, last_step, Some(Self::WINDOW), unix_secs)
            .map_err(|_| MfaError::InvalidPayload("invalid TOTP secret"))
    }
}

/// Single-use backup-code generation, cleaning, and constant-time matching.
pub struct BackupCodeService;

impl BackupCodeService {
    /// Number of backup codes in a freshly generated set (`BackupCodeService.php`).
    pub const CODE_COUNT: usize = 16;

    /// Remaining-code count below which OxShelf displays the low-codes warning.
    pub const LOW_CODE_WARNING_THRESHOLD: usize = 5;

    /// Generates 16 unique lowercase alphanumeric `xxxxx-xxxxx` backup codes using a CSPRNG.
    pub fn generate_new_set() -> Vec<String> {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let mut rng = rand::rng();
        let mut codes = Vec::with_capacity(Self::CODE_COUNT);
        while codes.len() < Self::CODE_COUNT {
            let mut buf = [0u8; 11];
            for (idx, slot) in buf.iter_mut().enumerate() {
                if idx == 5 {
                    *slot = b'-';
                } else {
                    let choice = rng.random_range(0..ALPHABET.len());
                    *slot = ALPHABET[choice];
                }
            }
            let code = String::from_utf8(buf.to_vec()).unwrap_or_default();
            if !codes.iter().any(|existing| existing == &code) {
                codes.push(code);
            }
        }
        codes
    }

    /// Cleans user input matching `BackupCodeService::cleanInputCode`:
    /// `lowercase(replace(' ', '-', php_trim(code)))`.
    pub fn clean_input_code(code: &str) -> String {
        php_trim(code).replace(' ', "-").to_ascii_lowercase()
    }

    /// Finds the index of a matching backup code by comparing against EVERY stored code
    /// in constant time without short-circuiting.
    pub fn find_matching_index(input_code: &str, codes: &[String]) -> Option<usize> {
        let clean = Zeroizing::new(Self::clean_input_code(input_code));
        let clean_bytes = clean.as_bytes();
        // Branch-free selection of the first match: every code is compared and the
        // result is folded with constant-time primitives.
        let mut found = Choice::from(0);
        let mut matched: u64 = 0;
        for (idx, candidate) in codes.iter().enumerate() {
            let is_match = clean_bytes.ct_eq(candidate.as_bytes());
            matched.conditional_assign(&u64::try_from(idx).unwrap_or(u64::MAX), is_match & !found);
            found |= is_match;
        }
        bool::from(found).then(|| usize::try_from(matched).unwrap_or(usize::MAX))
    }

    /// Returns `true` if the cleaned input matches any code in `codes`.
    pub fn input_code_exists(input_code: &str, codes: &[String]) -> bool {
        Self::find_matching_index(input_code, codes).is_some()
    }

    /// Deduplicates a slice of backup codes preserving first-occurrence order using constant-time
    /// equality checks.
    pub fn deduplicate(codes: &[String]) -> Vec<String> {
        let mut unique: Vec<String> = Vec::with_capacity(codes.len());
        for candidate in codes {
            let mut seen = Choice::from(0);
            for existing in &unique {
                seen |= candidate.as_bytes().ct_eq(existing.as_bytes());
            }
            if !bool::from(seen) {
                unique.push(candidate.clone());
            }
        }
        unique
    }

    /// Removes EVERY copy of the matching code from `codes` after comparing against all entries
    /// in constant time without short-circuiting, returning the updated set if at least one entry
    /// matched.
    ///
    /// Removing all matching copies ensures legacy BookStack backup-code lists containing
    /// duplicate strings cannot be spent more than once.
    pub fn remove_input_code(input_code: &str, codes: &[String]) -> Option<Vec<String>> {
        let clean = Zeroizing::new(Self::clean_input_code(input_code));
        let clean_bytes = clean.as_bytes();
        let mut matches = Vec::with_capacity(codes.len());
        let mut found = Choice::from(0);
        for candidate in codes {
            let is_match = clean_bytes.ct_eq(candidate.as_bytes());
            found |= is_match;
            matches.push(bool::from(is_match));
        }
        if !bool::from(found) {
            return None;
        }
        let mut remaining = Vec::with_capacity(codes.len());
        for (candidate, is_match) in codes.iter().zip(matches) {
            if !is_match {
                remaining.push(candidate.clone());
            }
        }
        Some(remaining)
    }

    /// Returns `true` when the remaining backup code count should trigger the warning flash.
    pub const fn should_warn_low_codes(remaining_count: usize) -> bool {
        remaining_count < Self::LOW_CODE_WARNING_THRESHOLD
    }
}

/// Repository for encrypted `mfa_values` rows with transactional single-use consumption
/// and one-way legacy BookStack upgrade on write.
pub struct MfaValueRepo<'a>(pub(crate) &'a Repository);

impl<'a> MfaValueRepo<'a> {
    /// Creates an `mfa_values` repository bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Upserts a user's TOTP secret (and optional replay-protection `last_step`) in OxShelf v1 format.
    pub async fn upsert_totp(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        secret: &str,
        last_step: Option<u64>,
    ) -> Result<(), MfaError> {
        self.upsert_totp_for_epoch(app_key, user_id, secret, last_step, None)
            .await
    }

    /// Enrolls TOTP if the account still has the authenticated session's security epoch.
    /// Pass `None` only for a trusted caller without a browser session.
    ///
    /// ```no_run
    /// # async fn enroll(
    /// #     repo: &oxshelf_core::repository::Repository, key: &oxshelf_core::config::AppKey,
    /// #     user_id: u32, security_epoch: u64, secret: &str, step: u64,
    /// # ) -> Result<(), oxshelf_core::access::mfa::MfaError> {
    /// use oxshelf_core::access::mfa::MfaValueRepo;
    /// MfaValueRepo::new(repo)
    ///     .upsert_totp_for_epoch(Some(key), user_id, secret, Some(step), Some(security_epoch))
    ///     .await
    /// # }
    /// ```
    pub async fn upsert_totp_for_epoch(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        secret: &str,
        last_step: Option<u64>,
        expected_security_epoch: Option<u64>,
    ) -> Result<(), MfaError> {
        let key = app_key.ok_or(MfaError::EncryptionUnavailable)?;
        let record = TotpRecord::new(secret, last_step)?;
        let ciphertext = AppKeyEncrypter::new(key).encrypt_totp_v1(user_id, &record)?;
        self.upsert_raw(user_id, MfaMethod::Totp, &ciphertext, expected_security_epoch)
            .await
    }

    /// Upserts a user's backup-code set in OxShelf v1 format, deduplicating any repeated entries.
    pub async fn upsert_backup_codes(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        codes: &[String],
    ) -> Result<(), MfaError> {
        self.upsert_backup_codes_for_epoch(app_key, user_id, codes, None)
            .await
    }

    /// Enrolls recovery codes if the account still has the authenticated session's security epoch.
    /// Pass `None` only for a trusted caller without a browser session.
    ///
    /// ```no_run
    /// # async fn enroll(
    /// #     repo: &oxshelf_core::repository::Repository, key: &oxshelf_core::config::AppKey,
    /// #     user_id: u32, security_epoch: u64, codes: &[String],
    /// # ) -> Result<(), oxshelf_core::access::mfa::MfaError> {
    /// use oxshelf_core::access::mfa::MfaValueRepo;
    /// MfaValueRepo::new(repo)
    ///     .upsert_backup_codes_for_epoch(Some(key), user_id, codes, Some(security_epoch))
    ///     .await
    /// # }
    /// ```
    pub async fn upsert_backup_codes_for_epoch(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        codes: &[String],
        expected_security_epoch: Option<u64>,
    ) -> Result<(), MfaError> {
        let key = app_key.ok_or(MfaError::EncryptionUnavailable)?;
        validate_backup_codes(codes)?;
        let record = BackupCodesRecord::new(BackupCodeService::deduplicate(codes))?;
        let ciphertext = AppKeyEncrypter::new(key).encrypt_backup_codes_v1(user_id, &record)?;
        self.upsert_raw(
            user_id,
            MfaMethod::BackupCodes,
            &ciphertext,
            expected_security_epoch,
        )
        .await
    }

    async fn upsert_raw(
        &self,
        user_id: u32,
        method: MfaMethod,
        ciphertext: &str,
        expected_security_epoch: Option<u64>,
    ) -> Result<(), MfaError> {
        let table = self.0.table("mfa_values");
        let mut tx = self.0.pool.begin_write().await?;
        // Match reset_user_mfa: domain, account, then enrollment rows.
        self.0.lock_domain(&mut tx).await?;
        match self.0.lock_account(&mut tx, user_id).await {
            Err(DomainError::NotFound | DomainError::Forbidden) => return Err(MfaError::StaleSession),
            result => {
                result?;
            }
        }
        if let Some(expected) = expected_security_epoch
            && self.0.security_epoch_on(&mut tx, user_id).await? != expected
        {
            return Err(MfaError::StaleSession);
        }
        let existing: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE user_id=? AND method=? ORDER BY id LIMIT 1 FOR UPDATE"
        )))
        .bind(user_id)
        .bind(method.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(id) = existing {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET value=?, updated_at=CURRENT_TIMESTAMP WHERE id=?"
            )))
            .bind(ciphertext)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            // Clean up any duplicate rows if an older database somehow contained more than one.
            crate::db::query(AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE user_id=? AND method=? AND id<>?"
            )))
            .bind(user_id)
            .bind(method.as_str())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        } else {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (user_id, method, value, created_at, updated_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
            )))
            .bind(user_id)
            .bind(method.as_str())
            .bind(ciphertext)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Reads and decrypts a user's TOTP enrollment (legacy BookStack or OxShelf v1).
    pub async fn get_totp(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
    ) -> Result<Option<(TotpRecord, MfaRowFormat)>, MfaError> {
        let key = app_key.ok_or(MfaError::EncryptionUnavailable)?;
        let Some(stored) = self.get_raw(user_id, MfaMethod::Totp).await? else {
            return Ok(None);
        };
        AppKeyEncrypter::new(key).decrypt_totp(user_id, &stored).map(Some)
    }

    /// Reads and decrypts a user's backup codes (legacy BookStack or OxShelf v1).
    pub async fn get_backup_codes(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
    ) -> Result<Option<(BackupCodesRecord, MfaRowFormat)>, MfaError> {
        let key = app_key.ok_or(MfaError::EncryptionUnavailable)?;
        let Some(stored) = self.get_raw(user_id, MfaMethod::BackupCodes).await? else {
            return Ok(None);
        };
        AppKeyEncrypter::new(key)
            .decrypt_backup_codes(user_id, &stored)
            .map(Some)
    }

    async fn get_raw(&self, user_id: u32, method: MfaMethod) -> Result<Option<String>, MfaError> {
        let table = self.0.table("mfa_values");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {table} WHERE user_id=? AND method=? ORDER BY id LIMIT 1"
        )))
        .bind(user_id)
        .bind(method.as_str())
        .fetch_optional(&self.0.pool)
        .await?)
    }

    /// Atomically verifies `code` against the user's `FOR UPDATE`-locked TOTP enrollment and
    /// advances its replay counter (`last_step`) inside the same transaction, upgrading legacy
    /// BookStack rows to OxShelf v1.
    ///
    /// Verifying inside the locked transaction eliminates TOCTOU races where a concurrent TOTP
    /// secret replacement could otherwise accept a code generated for the previous secret.
    pub async fn verify_and_consume_totp(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        code: &str,
    ) -> Result<bool, MfaError> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.verify_and_consume_totp_at(app_key, user_id, code, now_secs)
            .await
    }

    /// Deterministic version of [`Self::verify_and_consume_totp`] evaluated at an explicit Unix
    /// timestamp `unix_secs`.
    pub async fn verify_and_consume_totp_at(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        code: &str,
        unix_secs: u64,
    ) -> Result<bool, MfaError> {
        let key = app_key.ok_or(MfaError::EncryptionUnavailable)?;
        let encrypter = AppKeyEncrypter::new(key);
        let table = self.0.table("mfa_values");
        let mut tx = self.0.pool.begin_write().await?;
        let row: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id, value FROM {table} WHERE user_id=? AND method=? ORDER BY id LIMIT 1 FOR UPDATE"
        )))
        .bind(user_id)
        .bind(MfaMethod::Totp.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, original)) = row else {
            return Ok(false);
        };
        let (record, _format) = encrypter.decrypt_totp(user_id, &original)?;
        let Some(matched_step) =
            TotpService::verify_code_newer_at(record.secret(), code, record.last_step, unix_secs)?
        else {
            return Ok(false);
        };
        let updated_record = TotpRecord::new(record.secret(), Some(matched_step))?;
        let updated_value = encrypter.encrypt_totp_v1(user_id, &updated_record)?;
        let res = crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET value=?, updated_at=CURRENT_TIMESTAMP WHERE id=? AND value=?"
        )))
        .bind(&updated_value)
        .bind(id)
        .bind(&original)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() != 1 {
            return Err(MfaError::ConcurrentModification);
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Atomically verifies and removes ALL matching copies of a single-use backup code inside a
    /// `SELECT ... FOR UPDATE` transaction with compare-and-swap, deduplicating any remaining
    /// legacy duplicates and upgrading legacy BookStack rows to OxShelf v1.
    ///
    /// Returns `Ok(Some(remaining_count))` on a valid spend, or `Ok(None)` when the code
    /// does not match or no backup-codes row exists.
    pub async fn consume_backup_code(
        &self,
        app_key: Option<&AppKey>,
        user_id: u32,
        input_code: &str,
    ) -> Result<Option<usize>, MfaError> {
        let key = app_key.ok_or(MfaError::EncryptionUnavailable)?;
        let encrypter = AppKeyEncrypter::new(key);
        let table = self.0.table("mfa_values");
        let mut tx = self.0.pool.begin_write().await?;
        let row: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id, value FROM {table} WHERE user_id=? AND method=? ORDER BY id LIMIT 1 FOR UPDATE"
        )))
        .bind(user_id)
        .bind(MfaMethod::BackupCodes.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, original)) = row else {
            return Ok(None);
        };
        let (record, _format) = encrypter.decrypt_backup_codes(user_id, &original)?;
        let Some(mut remaining) = BackupCodeService::remove_input_code(input_code, record.codes()) else {
            return Ok(None);
        };
        let deduped = BackupCodeService::deduplicate(&remaining);
        zeroize_codes(&mut remaining);
        let remaining_count = deduped.len();
        let updated_record = BackupCodesRecord::new(deduped)?;
        let updated_value = encrypter.encrypt_backup_codes_v1(user_id, &updated_record)?;
        let res = crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET value=?, updated_at=CURRENT_TIMESTAMP WHERE id=? AND value=?"
        )))
        .bind(&updated_value)
        .bind(id)
        .bind(&original)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() != 1 {
            return Err(MfaError::ConcurrentModification);
        }
        tx.commit().await?;
        Ok(Some(remaining_count))
    }

    /// Deletes a single MFA method for `user_id`.
    pub async fn delete_method(&self, user_id: u32, method: MfaMethod) -> DomainResult<u64> {
        let table = self.0.table("mfa_values");
        Ok(crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE user_id=? AND method=?"
        )))
        .bind(user_id)
        .bind(method.as_str())
        .execute(&self.0.pool)
        .await?
        .rows_affected())
    }

    /// Deletes all MFA rows for `user_id`.
    pub async fn delete_all_for_user(&self, user_id: u32) -> DomainResult<u64> {
        let table = self.0.table("mfa_values");
        Ok(
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
                .bind(user_id)
                .execute(&self.0.pool)
                .await?
                .rows_affected(),
        )
    }

    /// Returns `true` if `user_id` has at least one row in `mfa_values`.
    pub async fn has_any_for_user(&self, user_id: u32) -> DomainResult<bool> {
        let table = self.0.table("mfa_values");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {table} WHERE user_id=?)"
        )))
        .bind(user_id)
        .fetch_one(&self.0.pool)
        .await?)
    }

    /// Lists distinct configured MFA methods for `user_id`, reverse-sorted (`totp` before `backup_codes`).
    pub async fn list_methods_for_user(&self, user_id: u32) -> DomainResult<Vec<MfaMethod>> {
        let table = self.0.table("mfa_values");
        let rows: Vec<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT DISTINCT method FROM {table} WHERE user_id=? ORDER BY method DESC"
        )))
        .bind(user_id)
        .fetch_all(&self.0.pool)
        .await?;
        Ok(rows.into_iter().filter_map(|m| MfaMethod::parse(&m)).collect())
    }

    /// Counts total rows in `mfa_values` (used to warn on startup when `APP_KEY` is missing).
    pub async fn count_rows(&self) -> DomainResult<u64> {
        let table = self.0.table("mfa_values");
        let count: i64 = crate::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&self.0.pool)
            .await?;
        Ok(u64::try_from(count).unwrap_or(0))
    }
}

/// Partial-login state held in the server-side session while awaiting MFA or email confirmation.
///
/// Mirrors BookStack's `auth-login-last-attempted` (1-hour TTL) and binds to the M1
/// credential fingerprint and security epoch so password changes and MFA resets invalidate pending logins.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingLogin {
    /// Account ID that passed first-factor authentication.
    pub user_id: u32,
    /// Original login method (`standard`, `ldap`, `oidc`, `saml2`, or social driver).
    pub method: String,
    /// Unix timestamp (seconds) when the partial login began.
    pub started_at: i64,
    /// M1 credential fingerprint bound to the session secret.
    pub credential_fingerprint: String,
    /// Account security epoch at first-factor authentication.
    #[serde(default)]
    pub security_epoch: u64,
}

impl PendingLogin {
    /// Partial-login lifetime in seconds (1 hour, matching `LoginService.php:105`).
    pub const TTL_SECONDS: i64 = 3600;

    /// Returns `true` when this pending login is older than 1 hour.
    pub const fn is_expired(&self, now_unix: i64) -> bool {
        self.started_at < now_unix.saturating_sub(Self::TTL_SECONDS)
    }

    /// Returns `true` when this pending login belongs to `user_id` with a matching fingerprint.
    pub fn matches_user(&self, user_id: u32, current_fingerprint: &str) -> bool {
        self.user_id == user_id
            && bool::from(
                self.credential_fingerprint
                    .as_bytes()
                    .ct_eq(current_fingerprint.as_bytes()),
            )
    }
}

impl fmt::Debug for PendingLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogin")
            .field("user_id", &self.user_id)
            .field("method", &self.method)
            .field("started_at", &self.started_at)
            .field("credential_fingerprint", &"[REDACTED]")
            .finish()
    }
}

/// Server-side session marker proving MFA passed for `(user_id, credential_fingerprint)`.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct MfaVerifiedMarker {
    /// Verified user ID.
    pub user_id: u32,
    /// Credential fingerprint bound to the session's CSRF key.
    pub credential_fingerprint: String,
}

impl MfaVerifiedMarker {
    /// BookStack-compatible session key name (`mfa-verification-passed:{user_id}`).
    pub fn session_key(user_id: u32) -> String {
        format!("mfa-verification-passed:{user_id}")
    }

    /// Returns `true` when the marker matches `user_id` and `current_fingerprint` in constant time.
    pub fn matches(&self, user_id: u32, current_fingerprint: &str) -> bool {
        self.user_id == user_id
            && bool::from(
                self.credential_fingerprint
                    .as_bytes()
                    .ct_eq(current_fingerprint.as_bytes()),
            )
    }
}

impl fmt::Debug for MfaVerifiedMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MfaVerifiedMarker")
            .field("user_id", &self.user_id)
            .field("credential_fingerprint", &"[REDACTED]")
            .finish()
    }
}

/// Session lifecycle action required by an MFA state transition (ADR 0009).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionRotation {
    /// No rotation required.
    None,
    /// Rotate both the session ID and the CSRF token (on partial-login entry and completion).
    RotateSessionAndCsrf,
}

/// Serializable MFA & partial-login session slice embedded in the server-side web session.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MfaSessionState {
    /// Active partial login awaiting MFA or email confirmation.
    #[serde(default)]
    pub pending_login: Option<PendingLogin>,
    /// Verified MFA marker bound to the active credential fingerprint.
    #[serde(default)]
    pub verified: Option<MfaVerifiedMarker>,
}

impl MfaSessionState {
    /// Stores a pending login and signals that the session ID and CSRF token must rotate.
    pub fn start_pending_login(&mut self, pending: PendingLogin) -> SessionRotation {
        self.pending_login = Some(pending);
        SessionRotation::RotateSessionAndCsrf
    }

    /// Returns the active pending login, clearing and returning `None` if expired.
    pub fn active_pending_login(&mut self, now_unix: i64) -> Option<&PendingLogin> {
        if self
            .pending_login
            .as_ref()
            .is_some_and(|pending| pending.is_expired(now_unix))
        {
            self.pending_login = None;
        }
        self.pending_login.as_ref()
    }

    /// Clears any pending partial login (on completion, throttle lockout, logout, or credential change).
    pub fn clear_pending_login(&mut self) {
        self.pending_login = None;
    }

    /// Marks the session MFA-verified for `(user_id, credential_fingerprint)` and signals
    /// session ID + CSRF rotation upon login completion.
    pub fn mark_verified(&mut self, user_id: u32, credential_fingerprint: String) -> SessionRotation {
        self.verified = Some(MfaVerifiedMarker {
            user_id,
            credential_fingerprint,
        });
        SessionRotation::RotateSessionAndCsrf
    }

    /// Returns `true` when the session holds a valid verified marker for `(user_id, current_fingerprint)`.
    pub fn is_verified_for(&self, user_id: u32, current_fingerprint: &str) -> bool {
        self.verified
            .as_ref()
            .is_some_and(|marker| marker.matches(user_id, current_fingerprint))
    }

    /// Clears the verified marker.
    pub fn clear_verified(&mut self) {
        self.verified = None;
    }

    /// Re-keys the pending login and verified marker after a session ID + CSRF rotation.
    ///
    /// The M1 credential fingerprint is an HMAC keyed by the session's CSRF token, so every
    /// [`SessionRotation::RotateSessionAndCsrf`] changes it. The web layer must call this with the
    /// fingerprints computed before and after rotation; state bound to any other fingerprint or
    /// user is cleared (fail closed) rather than carried over.
    pub fn rebind_fingerprint(&mut self, user_id: u32, previous: &str, current: &str) {
        match self.pending_login.as_mut() {
            Some(pending) if pending.matches_user(user_id, previous) => {
                pending.credential_fingerprint = current.to_owned();
            }
            Some(_) => self.pending_login = None,
            None => {}
        }
        match self.verified.as_mut() {
            Some(marker) if marker.matches(user_id, previous) => {
                marker.credential_fingerprint = current.to_owned();
            }
            Some(_) => self.verified = None,
            None => {}
        }
    }
}

/// Database-backed MFA requirement checks (`MfaSession.php`).
pub struct MfaSession<'a>(pub(crate) &'a Repository);

impl<'a> MfaSession<'a> {
    /// Creates an MFA session service bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Returns `true` when `user_id` has enrolled MFA methods OR holds a role with `mfa_enforced=TRUE`.
    pub async fn is_required_for_user(&self, user_id: u32) -> DomainResult<bool> {
        Ok(MfaValueRepo::new(self.0).has_any_for_user(user_id).await?
            || self.user_role_enforces_mfa(user_id).await?)
    }

    /// Returns `true` when MFA is required for `user_id` but they have no `mfa_values` yet.
    pub async fn is_pending_mfa_setup(&self, user_id: u32) -> DomainResult<bool> {
        let has_values = MfaValueRepo::new(self.0).has_any_for_user(user_id).await?;
        if has_values {
            return Ok(false);
        }
        self.user_role_enforces_mfa(user_id).await
    }

    /// Returns `true` when any role assigned to `user_id` has `mfa_enforced=TRUE`.
    pub async fn user_role_enforces_mfa(&self, user_id: u32) -> DomainResult<bool> {
        let roles = self.0.table("roles");
        let membership = self.0.table("role_user");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {roles} r JOIN {membership} m ON m.role_id=r.id WHERE m.user_id=? AND r.mfa_enforced=TRUE)"
        )))
        .bind(user_id)
        .fetch_one(&self.0.pool)
        .await?)
    }
}

/// Outcome of an MFA verification rate-limit check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MfaRateLimitDecision {
    /// Request is within both per-user and per-IP budgets.
    Allowed,
    /// Limit reached: caller must clear partial login and return HTTP 429 redirecting to `/login`.
    LockedOut {
        /// Retry delay reported in `auth.mfa_throttle` (60 seconds).
        retry_after_secs: u64,
        /// Always `true`: ADR 0009 clears partial login on lockout.
        clear_partial_login: bool,
    },
}

/// In-process bounded MFA verification rate limiter matching `MfaVerificationLimiter.php`.
///
/// Enforces 5 attempts/minute per user (blocks on 6th) and 60 attempts/minute per IP (blocks on 61st).
///
/// Memory is bounded in both dimensions:
/// - each bucket keeps at most `limit + 1` timestamps (the newest ones), which preserves the
///   sliding-window `count > limit` decision exactly;
/// - IP buckets (attacker-controlled cardinality, e.g. IPv6 or spoofed proxies) are capped and
///   evict the stalest IP bucket when full, but can never evict a per-user bucket;
/// - user buckets are capped separately and fail closed (locked out) when full, so flooding can
///   never reset the per-user budget that guards a known account's second factor.
#[derive(Debug, Default)]
pub struct MfaVerificationLimiter {
    users: HashMap<u32, VecDeque<Instant>>,
    ips: HashMap<IpAddr, VecDeque<Instant>>,
    next_prune: Option<Instant>,
}

impl MfaVerificationLimiter {
    /// Maximum allowed attempts per user per minute (blocks at `MAX_USER_ATTEMPTS + 1 = 6`).
    pub const MAX_USER_ATTEMPTS: usize = 5;
    /// Maximum allowed attempts per IP per minute (blocks at `MAX_IP_ATTEMPTS + 1 = 61`).
    pub const MAX_IP_ATTEMPTS: usize = 60;
    /// Sliding window / decay period (60 seconds).
    pub const WINDOW: Duration = Duration::from_secs(60);
    /// Maximum tracked IP buckets; the stalest IP bucket is evicted when full.
    pub const MAX_IP_BUCKETS: usize = 4096;
    /// Maximum tracked user buckets; new users fail closed when full.
    pub const MAX_USER_BUCKETS: usize = 65_536;

    /// Creates a new empty limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Formats the BookStack per-user limiter key (`mfa-attempt::user::<id>`).
    pub fn user_key(user_id: u32) -> String {
        format!("mfa-attempt::user::{user_id}")
    }

    /// Formats the BookStack per-IP limiter key (`mfa-attempt::request::<ip>`).
    pub fn ip_key(ip: IpAddr) -> String {
        format!("mfa-attempt::request::{ip}")
    }

    /// Increments both user and IP buckets (before checking, matching `MfaVerificationLimiter.php`).
    pub fn increment_attempts(&mut self, user_id: u32, ip: Option<IpAddr>, now: Instant) {
        self.prune_if_due(now);
        hit(
            &mut self.users,
            user_id,
            now,
            Self::MAX_USER_ATTEMPTS + 1,
            Self::MAX_USER_BUCKETS,
            false,
        );
        if let Some(ip) = ip {
            hit(
                &mut self.ips,
                ip,
                now,
                Self::MAX_IP_ATTEMPTS + 1,
                Self::MAX_IP_BUCKETS,
                true,
            );
        }
    }

    /// Decrements both user and IP buckets on successful MFA verification.
    pub fn decrement_attempts(&mut self, user_id: u32, ip: Option<IpAddr>, now: Instant) {
        decrement(&mut self.users, &user_id, now);
        if let Some(ip) = ip {
            decrement(&mut self.ips, &ip, now);
        }
    }

    /// Returns `true` when user hits >= 6 or IP hits >= 61 (`max + 1` semantics).
    ///
    /// Fails closed when the user could not be tracked because the user map is full.
    pub fn has_hit_limit(&mut self, user_id: u32, ip: Option<IpAddr>, now: Instant) -> bool {
        let user_hits = match count(&mut self.users, &user_id, now) {
            0 if self.users.len() >= Self::MAX_USER_BUCKETS => return true,
            hits => hits,
        };
        if user_hits > Self::MAX_USER_ATTEMPTS {
            return true;
        }
        ip.is_some_and(|ip| count(&mut self.ips, &ip, now) > Self::MAX_IP_ATTEMPTS)
    }

    /// Increments both keys and evaluates whether the attempt is locked out.
    pub fn record_and_check(
        &mut self,
        user_id: u32,
        ip: Option<IpAddr>,
        now: Instant,
    ) -> MfaRateLimitDecision {
        self.increment_attempts(user_id, ip, now);
        if self.has_hit_limit(user_id, ip, now) {
            MfaRateLimitDecision::LockedOut {
                retry_after_secs: Self::WINDOW.as_secs(),
                clear_partial_login: true,
            }
        } else {
            MfaRateLimitDecision::Allowed
        }
    }

    /// Number of tracked (user, IP) buckets.
    pub fn tracked_buckets(&self) -> (usize, usize) {
        (self.users.len(), self.ips.len())
    }

    fn prune_if_due(&mut self, now: Instant) {
        if self.next_prune.is_none_or(|next| now >= next) {
            prune(&mut self.users, now);
            prune(&mut self.ips, now);
            self.next_prune = Some(now + Duration::from_secs(5));
        }
    }
}

fn expire(times: &mut VecDeque<Instant>, now: Instant) {
    while times
        .front()
        .is_some_and(|t| now.duration_since(*t) >= MfaVerificationLimiter::WINDOW)
    {
        times.pop_front();
    }
}

fn prune<K>(buckets: &mut HashMap<K, VecDeque<Instant>>, now: Instant) {
    buckets.retain(|_, times| {
        expire(times, now);
        !times.is_empty()
    });
}

fn hit<K: Copy + Eq + std::hash::Hash>(
    buckets: &mut HashMap<K, VecDeque<Instant>>,
    key: K,
    now: Instant,
    keep: usize,
    max_buckets: usize,
    evict_stalest: bool,
) {
    if buckets.len() >= max_buckets && !buckets.contains_key(&key) {
        prune(buckets, now);
        if buckets.len() >= max_buckets {
            if !evict_stalest {
                // Fail closed: `has_hit_limit` reports an untracked key as locked out.
                return;
            }
            if let Some(stalest) = buckets
                .iter()
                .min_by_key(|(_, times)| times.back().copied())
                .map(|(k, _)| *k)
            {
                buckets.remove(&stalest);
            }
        }
    }
    let times = buckets.entry(key).or_default();
    expire(times, now);
    times.push_back(now);
    while times.len() > keep {
        times.pop_front();
    }
}

fn count<K: Eq + std::hash::Hash>(
    buckets: &mut HashMap<K, VecDeque<Instant>>,
    key: &K,
    now: Instant,
) -> usize {
    let Some(times) = buckets.get_mut(key) else {
        return 0;
    };
    expire(times, now);
    let hits = times.len();
    if hits == 0 {
        buckets.remove(key);
    }
    hits
}

fn decrement<K: Eq + std::hash::Hash>(buckets: &mut HashMap<K, VecDeque<Instant>>, key: &K, now: Instant) {
    if let Some(times) = buckets.get_mut(key) {
        expire(times, now);
        times.pop_back();
        if times.is_empty() {
            buckets.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    // Fixtures generated with PHP 8.5 openssl_encrypt("AES-256-CBC") + hash_hmac("sha256") + serialize().
    const FIXTURE_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    const PHP_TOTP_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoidGVWN2xrWGxRWHczXC9hS0dZRnRHazcxOEg2Y0dEWk5LdHpBem1aQjlJZUU9IiwibWFjIjoiOGE3NTc5NGRlNWU0YTRlYTY5YjM5ZDliOWY0M2ZlM2IzMmY1OTk3MmY2ODQ3ZjY4MzViYzk4ZWYzOWNmMmM3NiIsInRhZyI6IiJ9";
    const PHP_CODES_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoiQVk1NmRsNVJcL0t4bE9KT2p5ZjErTXBZTEJoUDZZT0lrY0xCQ28zQmZsOUMyaHp5WUQ5M2xDb2hwU1g5cEpHWHRBdnVZa21xMFJPM00rQ0lod1d5S3ExT1JHQkVycmVUSlVYQXdwdUVOUnp2aVBSb3hRZUJWVVZGMnQrbnVYYnY3IiwibWFjIjoiNDIzMGRjMTFhNmRiZTU0OWIwOGI4MWYwZTZiMmI0YjdlYWQ0MmVjMTMzNTNiNGI3NDViZmQ5OTM0NGVlMTIyMiIsInRhZyI6IiJ9";
    const PHP_OBJ_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoiMUhuUk51blN3OStxU0paUVkrRHhub0pTelNJNmZZb21PRmlndThGV0daND0iLCJtYWMiOiI4MmJhYmU5MjBjMjBiZWQyZDBhZmQ4OTU4ZDM4NDFhMGE0NzZiMjk5NTk1ZGZmMWEwNDIwZjUzNjZlMjI0MjcxIiwidGFnIjoiIn0=";
    const PHP_ARRAY_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoiZHB4bHZJbnl6dVlrbVlRbUZiYXJlc2Z0cUY0OG81N1p6cFBDRzN0SkR5TT0iLCJtYWMiOiI2NGY0YWEzMTIxOGM3ODVjYzZhOGEzODI5MTFiMjk3MGExMDczZjVjMGRkNTViYzkwODg4M2UyYzExZDFmZjRlIiwidGFnIjoiIn0=";
    const PHP_INT_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoiVHp1XC9UeVZPXC9ZSTN5VzJNZGlDSDJ3PT0iLCJtYWMiOiI1MjhlOWVjOWE2Yjg5Y2M1ZmExMDllZjc1OTc5ZWE5OTRmN2I3OGVkNDhkN2M1ZmY2YjVjZGMxMjhiNjRiNWRhIiwidGFnIjoiIn0=";

    fn fixture_key() -> Result<AppKey, Box<dyn std::error::Error>> {
        Ok(AppKey::parse(FIXTURE_KEY)?)
    }

    #[test]
    fn decrypts_real_php_laravel_totp_and_backup_code_fixtures() -> Result<(), Box<dyn std::error::Error>> {
        let key = fixture_key()?;
        let enc = AppKeyEncrypter::new(&key);

        let (totp, fmt) = enc.decrypt_totp(7, PHP_TOTP_FIXTURE)?;
        assert_eq!(fmt, MfaRowFormat::LegacyLaravel);
        assert_eq!(totp.secret(), "JBSWY3DPEHPK3PXP");
        assert_eq!(totp.last_step, None);
        assert!(!format!("{totp:?}").contains("JBSWY3DPEHPK3PXP"));

        let (codes, fmt) = enc.decrypt_backup_codes(7, PHP_CODES_FIXTURE)?;
        assert_eq!(fmt, MfaRowFormat::LegacyLaravel);
        assert_eq!(
            codes.codes(),
            &[
                "abcde-12345",
                "fghij-67890",
                "klmno-abcde",
                "pqrst-54321",
                "uvwxy-09876",
                "zzzzz-11111",
            ]
        );
        assert!(!format!("{codes:?}").contains("abcde-12345"));
        Ok(())
    }

    #[test]
    fn rejects_non_string_php_serialization_and_tampering() -> Result<(), Box<dyn std::error::Error>> {
        let key = fixture_key()?;
        let enc = AppKeyEncrypter::new(&key);

        // Non-string PHP serialization payloads must be rejected cleanly.
        for bad in [PHP_OBJ_FIXTURE, PHP_ARRAY_FIXTURE, PHP_INT_FIXTURE] {
            assert!(matches!(
                enc.decrypt_totp(7, bad),
                Err(MfaError::UnsupportedPhpSerialization)
            ));
        }

        // Direct parser boundary tests.
        assert_eq!(parse_php_serialized_string(br#"s:0:"";"#)?, "");
        assert_eq!(parse_php_serialized_string("s:3:\"hé\";".as_bytes())?, "hé");
        for malformed in [
            br#"O:8:"stdClass":0:{}"#.as_slice(),
            br#"a:1:{i:0;s:1:"x";}"#,
            br#"i:42;"#,
            br#"b:1;"#,
            br#"N;"#,
            br#"C:3:"Foo":0:{}"#,
            br#"r:1;"#,
            br#"R:1;"#,
            br#"s:3:"abcd";"#,
            br#"s:5:"abcd";"#,
            br#"s:4:"abcd";extra"#,
            br#"s:04:"abcd";"#,
            br#"s:-1:"";"#,
            "s:2:\"hé\";".as_bytes(), // UTF-8 byte length is 3, not 2
        ] {
            assert!(
                matches!(
                    parse_php_serialized_string(malformed),
                    Err(MfaError::UnsupportedPhpSerialization)
                ),
                "accepted malformed PHP payload: {:?}",
                String::from_utf8_lossy(malformed)
            );
        }

        // Tampered MAC rejected BEFORE decryption.
        let mut decoded = base64::engine::general_purpose::STANDARD.decode(PHP_TOTP_FIXTURE)?;
        let json = String::from_utf8(decoded.clone())?;
        let tampered_mac_json = json.replace("8a75794d", "00000000");
        let tampered_mac_b64 = base64::engine::general_purpose::STANDARD.encode(tampered_mac_json);
        assert!(matches!(
            enc.decrypt_totp(7, &tampered_mac_b64),
            Err(MfaError::AuthenticationFailed)
        ));

        // Tampered ciphertext rejected by MAC check.
        let tampered_ct_json = json.replace("teV7lkXl", "AAAAAAAA");
        let tampered_ct_b64 = base64::engine::general_purpose::STANDARD.encode(tampered_ct_json);
        assert!(matches!(
            enc.decrypt_totp(7, &tampered_ct_b64),
            Err(MfaError::AuthenticationFailed)
        ));

        // Wrong APP_KEY rejected.
        let other_key = AppKey::from_bytes([0x55; 32]);
        assert!(matches!(
            AppKeyEncrypter::new(&other_key).decrypt_totp(7, PHP_TOTP_FIXTURE),
            Err(MfaError::AuthenticationFailed)
        ));

        // Oversized envelope rejected.
        let huge = "A".repeat(MAX_MFA_ENVELOPE_BYTES + 1);
        assert!(matches!(
            enc.decrypt_totp(7, &huge),
            Err(MfaError::EnvelopeTooLarge)
        ));

        // Invalid padding under a validly MAC'd ciphertext returns DecryptionFailed.
        let mut bad_ct = vec![0xFFu8; 16];
        let iv_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let val_b64 = base64::engine::general_purpose::STANDARD.encode(&bad_ct);
        let mut mac = <Hmac<Sha256> as HmacKeyInit>::new_from_slice(key.as_bytes())?;
        mac.update(iv_b64.as_bytes());
        mac.update(val_b64.as_bytes());
        let mac_hex = hex::encode(mac.finalize().into_bytes());
        let bad_pad_json = serde_json::json!({
            "iv": iv_b64,
            "value": val_b64,
            "mac": mac_hex,
            "tag": ""
        })
        .to_string();
        let bad_pad_b64 = base64::engine::general_purpose::STANDARD.encode(bad_pad_json);
        assert!(matches!(
            LegacyMfaReader::new(&key).decrypt_raw(&bad_pad_b64),
            Err(MfaError::DecryptionFailed)
        ));
        bad_ct.zeroize();
        decoded.zeroize();
        Ok(())
    }

    #[test]
    fn oxshelf_v1_envelope_binds_user_and_method_aad() -> Result<(), Box<dyn std::error::Error>> {
        let key = fixture_key()?;
        let enc = AppKeyEncrypter::new(&key);
        let record = TotpRecord::new("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", Some(99))?;
        let ct = enc.encrypt_totp_v1(42, &record)?;
        assert!(ct.starts_with(OXSHELF_MFA_V1_PREFIX));

        let (dec, fmt) = enc.decrypt_totp(42, &ct)?;
        assert_eq!(fmt, MfaRowFormat::OxShelfV1);
        assert_eq!(dec, record);

        // Moving ciphertext to another user_id or method fails AEAD authentication.
        assert!(matches!(
            enc.decrypt_totp(43, &ct),
            Err(MfaError::AuthenticationFailed)
        ));
        assert!(matches!(
            enc.decrypt_backup_codes(42, &ct),
            Err(MfaError::AuthenticationFailed)
        ));
        Ok(())
    }

    #[test]
    fn backup_code_generation_cleaning_and_matching() {
        let codes = BackupCodeService::generate_new_set();
        assert_eq!(codes.len(), 16);
        let unique: std::collections::HashSet<&String> = codes.iter().collect();
        assert_eq!(unique.len(), 16);
        assert!(codes.iter().all(|c| is_valid_backup_code(c)));

        let sample = &codes[7];
        let spaced_upper = format!(" \t{}\r\n\0\x0B", sample.replace('-', " ").to_ascii_uppercase());
        assert_eq!(BackupCodeService::clean_input_code(&spaced_upper), *sample);
        assert_eq!(
            BackupCodeService::find_matching_index(&spaced_upper, &codes),
            Some(7)
        );
        assert!(BackupCodeService::input_code_exists(&spaced_upper, &codes));
        assert!(!BackupCodeService::input_code_exists("zzzzz-00000", &codes));

        let reduced = BackupCodeService::remove_input_code(&spaced_upper, &codes);
        assert_eq!(reduced.as_ref().map(Vec::len), Some(15));

        // Legacy BookStack sets can hold duplicates (uniqueness was checked before lowercasing):
        // spending a duplicated code removes EVERY matching copy atomically so it cannot be
        // spent more than once.
        let dupes: Vec<String> = [
            "aaaaa-11111",
            "bbbbb-22222",
            "ccccc-33333",
            "bbbbb-22222",
            "bbbbb-22222",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            BackupCodeService::find_matching_index("BBBBB 22222", &dupes),
            Some(1)
        );
        assert_eq!(
            BackupCodeService::remove_input_code("BBBBB 22222", &dupes),
            Some(vec!["aaaaa-11111".to_owned(), "ccccc-33333".to_owned()])
        );
        assert_eq!(
            BackupCodeService::deduplicate(&dupes),
            vec![
                "aaaaa-11111".to_owned(),
                "bbbbb-22222".to_owned(),
                "ccccc-33333".to_owned(),
            ]
        );
        assert_eq!(
            BackupCodeService::find_matching_index("ddddd-44444", &dupes),
            None
        );
        assert!(!BackupCodeService::should_warn_low_codes(5));
        assert!(BackupCodeService::should_warn_low_codes(4));
    }

    #[test]
    fn limiter_enforces_5_user_and_60_ip_boundaries_and_decrement() {
        let mut limiter = MfaVerificationLimiter::new();
        let ip = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)));
        let t0 = Instant::now();

        // 5 user attempts allowed; 6th blocks.
        for _ in 0..5 {
            assert_eq!(
                limiter.record_and_check(10, ip, t0),
                MfaRateLimitDecision::Allowed
            );
        }
        assert_eq!(
            limiter.record_and_check(10, ip, t0),
            MfaRateLimitDecision::LockedOut {
                retry_after_secs: 60,
                clear_partial_login: true,
            }
        );

        // Decrementing brings user back to 5 -> allowed again.
        limiter.decrement_attempts(10, ip, t0);
        assert!(!limiter.has_hit_limit(10, ip, t0));

        // Expiry after 60 seconds clears the window.
        let t1 = t0 + Duration::from_secs(61);
        assert_eq!(
            limiter.record_and_check(10, ip, t1),
            MfaRateLimitDecision::Allowed
        );

        // Per-IP limit: 60 attempts across distinct users allowed; 61st blocks.
        let mut ip_limiter = MfaVerificationLimiter::new();
        for user_id in 1..=60 {
            assert_eq!(
                ip_limiter.record_and_check(user_id, ip, t0),
                MfaRateLimitDecision::Allowed
            );
        }
        assert_eq!(
            ip_limiter.record_and_check(61, ip, t0),
            MfaRateLimitDecision::LockedOut {
                retry_after_secs: 60,
                clear_partial_login: true,
            }
        );
    }

    #[test]
    fn pending_login_and_verified_marker_lifecycle() {
        let mut state = MfaSessionState::default();
        let pending = PendingLogin {
            user_id: 5,
            method: "oidc".into(),
            started_at: 10_000,
            credential_fingerprint: "fp-secret".into(),
            security_epoch: 0,
        };
        assert!(!format!("{pending:?}").contains("fp-secret"));
        assert_eq!(
            state.start_pending_login(pending),
            SessionRotation::RotateSessionAndCsrf
        );
        assert!(state.active_pending_login(13_600).is_some());
        assert!(state.active_pending_login(13_601).is_none());

        assert_eq!(
            state.mark_verified(5, "fp-secret".into()),
            SessionRotation::RotateSessionAndCsrf
        );
        assert!(state.is_verified_for(5, "fp-secret"));
        assert!(!state.is_verified_for(5, "other-fp"));
        assert!(!state.is_verified_for(6, "fp-secret"));
        assert_eq!(MfaVerifiedMarker::session_key(5), "mfa-verification-passed:5");

        // CSRF rotation re-keys state bound to the previous fingerprint...
        state.start_pending_login(PendingLogin {
            user_id: 5,
            method: "oidc".into(),
            started_at: 13_000,
            credential_fingerprint: "fp-secret".into(),
            security_epoch: 0,
        });
        state.rebind_fingerprint(5, "fp-secret", "fp-rotated");
        assert!(state.is_verified_for(5, "fp-rotated"));
        assert!(!state.is_verified_for(5, "fp-secret"));
        assert!(
            state
                .active_pending_login(13_600)
                .is_some_and(|p| p.matches_user(5, "fp-rotated"))
        );
        // ...and fails closed for any other user or stale fingerprint.
        state.rebind_fingerprint(5, "stale-fp", "fp-next");
        assert!(state.verified.is_none());
        assert!(state.pending_login.is_none());
    }

    #[test]
    fn limiter_ip_flood_cannot_evict_user_budget_and_memory_is_bounded() {
        let mut limiter = MfaVerificationLimiter::new();
        let t0 = Instant::now();
        let victim_ip = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)));
        for _ in 0..5 {
            assert_eq!(
                limiter.record_and_check(77, victim_ip, t0),
                MfaRateLimitDecision::Allowed
            );
        }
        // Attacker sprays MFA attempts for another account from many distinct IPv6 addresses.
        for n in 0..(MfaVerificationLimiter::MAX_IP_BUCKETS as u128 * 2) {
            let ip = IpAddr::V6(std::net::Ipv6Addr::from(0x2001_0db8_u128 << 96 | n));
            let _ = limiter.record_and_check(78, Some(ip), t0 + Duration::from_millis(1));
        }
        let (users, ips) = limiter.tracked_buckets();
        assert_eq!(users, 2);
        assert!(ips <= MfaVerificationLimiter::MAX_IP_BUCKETS);
        // The victim's per-user budget survived the flood: the 6th guess is still blocked.
        let fresh_ip = Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)));
        assert!(matches!(
            limiter.record_and_check(77, fresh_ip, t0 + Duration::from_millis(2)),
            MfaRateLimitDecision::LockedOut { .. }
        ));
        // Each bucket stores at most `limit + 1` timestamps.
        assert!(
            limiter
                .users
                .values()
                .all(|t| t.len() <= MfaVerificationLimiter::MAX_USER_ATTEMPTS + 1)
        );

        // A full user map fails closed for untracked users instead of evicting live budgets.
        let mut full = MfaVerificationLimiter::new();
        for user_id in 0..u32::try_from(MfaVerificationLimiter::MAX_USER_BUCKETS).unwrap_or(u32::MAX) {
            full.increment_attempts(user_id, None, t0);
        }
        assert!(matches!(
            full.record_and_check(u32::MAX, None, t0),
            MfaRateLimitDecision::LockedOut { .. }
        ));
        // Once the window passes, pruning frees capacity again.
        assert_eq!(
            full.record_and_check(u32::MAX, None, t0 + Duration::from_secs(61)),
            MfaRateLimitDecision::Allowed
        );
    }

    #[test]
    fn totp_service_generates_160_bit_secrets_urls_and_enforces_replay_protection()
    -> Result<(), Box<dyn std::error::Error>> {
        let secret = TotpService::generate_secret()?;
        assert_eq!(secret.len(), 32);
        validate_totp_secret(&secret)?;

        let url = TotpService::generate_url("OxShelf Docs", "alice@example.test", &secret)?;
        assert_eq!(
            url,
            format!(
                "otpauth://totp/OxShelf%20Docs:alice%40example.test?secret={}&issuer=OxShelf%20Docs&algorithm=SHA1&digits=6&period=30",
                secret.as_str()
            )
        );

        let g2fa = Google2Fa::new();
        let ts = 1_700_000_100u64;
        let step = g2fa.get_timestamp(ts);
        let current_code = g2fa.oath_totp(&secret, step)?;
        let prev_code = g2fa.oath_totp(&secret, step - 1)?;
        let next_code = g2fa.oath_totp(&secret, step + 1)?;

        // First verification matches current step.
        assert_eq!(
            TotpService::verify_code_newer_at(&secret, &current_code, None, ts)?,
            Some(step)
        );
        // Replaying the same code or an older step within the ±1 window is rejected.
        assert_eq!(
            TotpService::verify_code_newer_at(&secret, &current_code, Some(step), ts)?,
            None
        );
        assert_eq!(
            TotpService::verify_code_newer_at(&secret, &prev_code, Some(step), ts)?,
            None
        );
        // Advancing to a strictly newer step succeeds.
        assert_eq!(
            TotpService::verify_code_newer_at(&secret, &next_code, Some(step), ts)?,
            Some(step + 1)
        );

        // Legacy 16-char BookStack secrets still verify and support replay protection.
        let legacy_secret = "JBSWY3DPEHPK3PXP";
        let legacy_code = g2fa.oath_totp(legacy_secret, step)?;
        assert_eq!(
            TotpService::verify_code_newer_at(legacy_secret, &legacy_code, None, ts)?,
            Some(step)
        );
        assert_eq!(
            TotpService::verify_code_newer_at(legacy_secret, &legacy_code, Some(step), ts)?,
            None
        );

        // Session setup secret encryption binds to user_id AAD.
        let key = fixture_key()?;
        let enc = AppKeyEncrypter::new(&key);
        let sealed = enc.encrypt_setup_totp_secret(7, &secret)?;
        assert_eq!(
            enc.decrypt_setup_totp_secret(7, &sealed)?.as_str(),
            secret.as_str()
        );
        assert!(matches!(
            enc.decrypt_setup_totp_secret(8, &sealed),
            Err(MfaError::AuthenticationFailed)
        ));
        Ok(())
    }
}
