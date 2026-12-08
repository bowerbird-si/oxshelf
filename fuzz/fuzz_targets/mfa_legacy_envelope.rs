//! Fuzzes legacy BookStack Laravel MFA envelopes, bounded PHP serialized string parsing,
//! OxShelf v1 AEAD envelopes, and TOTP/backup-code validation (T19).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::{
    access::mfa::{
        AppKeyEncrypter, BackupCodeService, LegacyMfaReader, MAX_MFA_ENVELOPE_BYTES, TotpService,
        is_valid_backup_code, parse_php_serialized_string, validate_totp_secret,
    },
    config::AppKey,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(parsed) = parse_php_serialized_string(data) {
        assert!(parsed.len() <= MAX_MFA_ENVELOPE_BYTES);
        assert!(data.starts_with(b"s:"));
        assert!(data.ends_with(b"\";"));
    }

    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };

    let key = AppKey::from_bytes(*b"0123456789abcdef0123456789abcdef");
    let enc = AppKeyEncrypter::new(&key);
    let legacy = LegacyMfaReader::new(&key);

    let _ = legacy.decrypt_raw(text);
    let _ = legacy.read_php_string(text);

    if let Ok((totp, _)) = enc.decrypt_totp(7, text) {
        assert!(validate_totp_secret(totp.secret()).is_ok());
        assert!(!format!("{totp:?}").contains(totp.secret()));
    }

    if let Ok((codes, _)) = enc.decrypt_backup_codes(7, text) {
        assert!(codes.codes().len() <= BackupCodeService::CODE_COUNT);
        for code in codes.codes() {
            assert!(is_valid_backup_code(code));
            assert!(!format!("{codes:?}").contains(code));
        }
    }

    let _ = validate_totp_secret(text);
    let _ = is_valid_backup_code(text);
    let _ = BackupCodeService::clean_input_code(text);
    let sample_codes = [
        "abcde-12345".to_owned(),
        "fghij-67890".to_owned(),
        "klmno-abcde".to_owned(),
    ];
    let _ = BackupCodeService::find_matching_index(text, &sample_codes);
    let _ = TotpService::verify_code_newer_at("JBSWY3DPEHPK3PXP", text, Some(100), 300_000);
});
