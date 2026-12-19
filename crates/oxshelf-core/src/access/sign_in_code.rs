//! Encoding and authentication for one-time operator sign-in codes.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use sha2::Sha256;
use zeroize::Zeroizing;

const PAYLOAD: usize = 37;
const LENGTH: usize = 69;
const VERSION: u8 = 1;
const LIFETIME_SECONDS: u64 = 900;

/// A sign-in code failed validation or could not be issued.
///
/// ```
/// use oxshelf_core::access::sign_in_code::verify;
/// assert!(verify(b"0123456789abcdef0123456789abcdef", "invalid", 100).is_err());
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
#[error("invalid sign-in code")]
pub struct InvalidCode;

/// Claims in a verified code. The account security epoch must still be checked during redemption.
///
/// ```
/// use oxshelf_core::access::sign_in_code::{issue, verify};
/// let code = issue(b"0123456789abcdef0123456789abcdef", 42, 0, 100)?;
/// assert_eq!(verify(b"0123456789abcdef0123456789abcdef", &code, 100)?.user_id(), 42);
/// # Ok::<(), oxshelf_core::access::sign_in_code::InvalidCode>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Claims {
    user_id: u32,
    epoch: u64,
    expires_at: u64,
}

impl Claims {
    /// The target account ID. See [verify] for an example.
    pub fn user_id(self) -> u32 {
        self.user_id
    }

    /// The security epoch at issuance. See [verify] for an example.
    pub fn epoch(self) -> u64 {
        self.epoch
    }

    /// The exclusive UTC expiry, in Unix seconds. See [verify] for an example.
    pub fn expires_at(self) -> u64 {
        self.expires_at
    }
}

fn signer(app_key: &[u8; 32]) -> Result<Hmac<Sha256>, InvalidCode> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, app_key)
        .expand(b"oxshelf sign-in-code v1", key.as_mut())
        .map_err(|_| InvalidCode)?;
    Hmac::new_from_slice(key.as_ref()).map_err(|_| InvalidCode)
}

/// Issues a code expiring 15 minutes after `now` (Unix seconds).
///
/// ```
/// use oxshelf_core::access::sign_in_code::issue;
/// assert_eq!(issue(b"0123456789abcdef0123456789abcdef", 42, 0, 100)?.len(), 92);
/// # Ok::<(), oxshelf_core::access::sign_in_code::InvalidCode>(())
/// ```
pub fn issue(app_key: &[u8; 32], user_id: u32, epoch: u64, now: u64) -> Result<String, InvalidCode> {
    let expiry = now.checked_add(LIFETIME_SECONDS).ok_or(InvalidCode)?;
    let mut data = Zeroizing::new([0u8; LENGTH]);
    data[0] = VERSION;
    data[1..5].copy_from_slice(&user_id.to_be_bytes());
    data[5..13].copy_from_slice(&expiry.to_be_bytes());
    data[13..21].copy_from_slice(&epoch.to_be_bytes());
    data[21..PAYLOAD].copy_from_slice(&rand::rng().random::<[u8; 16]>());
    let mut mac = signer(app_key)?;
    mac.update(&data[..PAYLOAD]);
    data[PAYLOAD..].copy_from_slice(&mac.finalize().into_bytes());
    Ok(URL_SAFE_NO_PAD.encode(data.as_ref()))
}

/// Authenticates a strict base64url code and checks its expiry against `now` (Unix seconds).
///
/// ```
/// use oxshelf_core::access::sign_in_code::{issue, verify};
/// let code = issue(b"0123456789abcdef0123456789abcdef", 42, 7, 100)?;
/// let claims = verify(b"0123456789abcdef0123456789abcdef", &code, 100)?;
/// assert_eq!((claims.user_id(), claims.epoch(), claims.expires_at()), (42, 7, 1000));
/// assert!(verify(b"0123456789abcdef0123456789abcdef", &code, 1000).is_err());
/// # Ok::<(), oxshelf_core::access::sign_in_code::InvalidCode>(())
/// ```
pub fn verify(app_key: &[u8; 32], code: &str, now: u64) -> Result<Claims, InvalidCode> {
    if code.len() != 92 {
        return Err(InvalidCode);
    }
    let mut data = Zeroizing::new([0u8; LENGTH]);
    let len = URL_SAFE_NO_PAD
        .decode_slice(code, data.as_mut())
        .map_err(|_| InvalidCode)?;
    if len != LENGTH || data[0] != VERSION {
        return Err(InvalidCode);
    }
    let mut mac = signer(app_key)?;
    mac.update(&data[..PAYLOAD]);
    mac.verify_slice(&data[PAYLOAD..]).map_err(|_| InvalidCode)?;
    let expires_at = u64::from_be_bytes(data[5..13].try_into().map_err(|_| InvalidCode)?);
    if now >= expires_at {
        return Err(InvalidCode);
    }
    Ok(Claims {
        user_id: u32::from_be_bytes(data[1..5].try_into().map_err(|_| InvalidCode)?),
        epoch: u64::from_be_bytes(data[13..21].try_into().map_err(|_| InvalidCode)?),
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_authenticates_the_entire_payload_and_checks_the_expiry() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let key = b"0123456789abcdef0123456789abcdef";
        let code = issue(key, 42, 9, 1000).unwrap();
        assert_eq!(code.len(), 92);
        let claims = verify(key, &code, 1899).unwrap();
        assert_eq!(claims.user_id(), 42);
        assert_eq!(claims.epoch(), 9);
        assert_eq!(claims.expires_at(), 1900);
        assert!(verify(key, &code, 1900).is_err());
        for idx in [0, 4, 12, 20, 36, 68] {
            let mut bytes = URL_SAFE_NO_PAD.decode(&code).unwrap();
            bytes[idx] ^= 1;
            assert!(verify(key, &URL_SAFE_NO_PAD.encode(bytes), 1000).is_err());
        }
        for bad in [&code[..91], &format!("{}!", &code[..91]), &format!("{code}=")] {
            assert!(verify(key, bad, 1000).is_err());
        }
    }
}
