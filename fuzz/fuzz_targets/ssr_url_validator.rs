//! Fuzzes `SsrUrlValidator` host-pattern compilation, URL syntax/scheme validation,
//! non-public IP rejection, and redirect resolution without network DNS calls (T14).

#![no_main]
#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use libfuzzer_sys::fuzz_target;
use oxshelf_core::ssr::SsrUrlValidator;

fuzz_target!(|data: &[u8]| {
    if data.len() > 8 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let mut lines = input.split('\n');
    let patterns = lines.next().unwrap_or("");
    let candidate = lines.next().unwrap_or(patterns);
    let redirect = lines.next().unwrap_or("");

    let strict = SsrUrlValidator::new(patterns, false);
    let internal_ok = SsrUrlValidator::new(patterns, true);

    let public_ips = [
        IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
    ];
    let private_ips = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];

    for validator in [&strict, &internal_ok] {
        for https_only in [false, true] {
            if let Ok((url, _explicit)) = validator.validate_url_pattern(candidate, https_only) {
                if https_only {
                    assert_eq!(url.scheme(), "https");
                }
                if let Ok(next) = SsrUrlValidator::resolve_redirect(&url, redirect, https_only)
                    && https_only
                {
                    assert_eq!(next.scheme(), "https");
                }
            }
            let _ = validator.validate_url_with_ips(candidate, https_only, &public_ips);
            let _ = validator.validate_url_with_ips(candidate, https_only, &private_ips);
        }
    }

    // Wildcard patterns with allow_internal=false must never admit non-public IPs or domain names
    // resolving to private/loopback/metadata IPs.
    let wildcard = SsrUrlValidator::new("*", false);
    if let Ok(url) = wildcard.validate_url_with_ips(candidate, false, &private_ips) {
        match url.host() {
            Some(url::Host::Ipv4(ip)) => assert!(SsrUrlValidator::is_public_ip(IpAddr::V4(ip))),
            Some(url::Host::Ipv6(ip)) => assert!(SsrUrlValidator::is_public_ip(IpAddr::V6(ip))),
            _ => panic!("wildcard accepted domain with private IPs: {url}"),
        }
    }

    if let Ok(ip) = candidate.trim().parse::<IpAddr>() {
        let _ = SsrUrlValidator::is_public_ip(ip);
    }
});
