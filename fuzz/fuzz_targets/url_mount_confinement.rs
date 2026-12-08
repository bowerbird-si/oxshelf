//! Fuzzes `OxShelfConfig` `APP_URL` mount parsing, URL segment confinement,
//! CSP source filtering, and `intended`/`_return` redirect confinement (T7).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::config::{
    OxShelfConfig, confine_redirect_target, csp_sources, decode_confined_path, relative_mount_path,
};

fuzz_target!(|data: &[u8]| {
    if data.len() > 8 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let mut lines = input.split('\n');
    let app_url = lines.next().unwrap_or("");
    let redirect = lines.next().unwrap_or(app_url);
    let segments: Vec<&str> = lines.take(16).collect();

    if let Ok(config) = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", app_url)]) {
        let mount = config.mount_path();
        if let Ok(built) = config.url(&segments) {
            assert!(relative_mount_path(mount, built.path()).is_some());
        }
        if let Some(safe) = confine_redirect_target(mount, redirect) {
            assert!(safe.starts_with('/'));
            assert!(!safe.starts_with("//"));
            assert!(!safe.contains(['\\', '#']));
            assert!(!safe.chars().any(char::is_control));
            let raw_path = safe.split('?').next().unwrap_or("");
            assert!(relative_mount_path(mount, raw_path).is_some());
        }
    }

    for mount in ["", "/kb", "/team/wiki"] {
        let _ = relative_mount_path(mount, input);
        if let Some(safe) = confine_redirect_target(mount, input) {
            assert!(safe.starts_with('/'));
            assert!(!safe.starts_with("//"));
            assert!(!safe.contains(['\\', '#']));
            assert!(!safe.chars().any(char::is_control));
        }
    }

    if let Some(decoded) = decode_confined_path(input) {
        assert!(!decoded.contains(['\\', '%', '?', '#']));
        assert!(!decoded.contains("//"));
        assert!(!decoded.chars().any(char::is_control));
        assert!(!decoded.split('/').any(|seg| matches!(seg, "." | "..")));
    }

    let _ = csp_sources(input, &["'self'"]);
});
