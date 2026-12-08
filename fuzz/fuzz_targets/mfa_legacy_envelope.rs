//! Fuzzes legacy BookStack Laravel MFA envelopes, bounded PHP serialized string parsing,
//! OxShelf v1 AEAD envelopes, and TOTP/backup-code validation (T19).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::mfa_legacy_envelope(data);
});
