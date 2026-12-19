//! Shared deterministic parser-exercise harnesses used by both `fuzz/fuzz_targets/`
//! and stable-Rust CI corpus replay tests.
//!
//! Keeping each target's input decoding, parser calls, and invariant assertions here ensures
//! libFuzzer and CI exercise the exact same code paths without duplication.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::{Duration, SystemTime},
};

use crate::db::QueryBuilder;

use crate::{
    access::{
        group_sync::{normalize_group_name, parse_role_external_auth_id, role_matches_group_names},
        mfa::{
            AppKeyEncrypter, BackupCodeService, LegacyMfaReader, MAX_MFA_ENVELOPE_BYTES, TotpService,
            is_valid_backup_code, parse_php_serialized_string, validate_totp_secret,
        },
    },
    attachments::{ByteRange, disposition, select_range, sniff_prefix},
    config::{
        AppKey, OxShelfConfig, confine_redirect_target, csp_sources, decode_confined_path,
        relative_mount_path,
    },
    exports::ZipExportReader,
    listing::{ListingQuery, ListingSpec},
    media::ObjectMeta,
    models::EntityType,
    references::{CrossLinkParser, CrossLinkTarget, PageIncludeParser},
    search::SearchOptions,
    ssr::{SsrError, SsrUrlValidator},
};

/// Upper bound applied to MFA fuzz inputs: strictly above `MAX_MFA_ENVELOPE_BYTES` (8 KiB)
/// so over-limit envelope paths stay covered while preventing unbounded allocations.
pub const MFA_FUZZ_INPUT_LIMIT: usize = MAX_MFA_ENVELOPE_BYTES * 2;

/// Exercises legacy Laravel MFA envelopes, bounded PHP serialized strings, OxShelf v1 AEAD
/// envelopes, and TOTP / backup-code validators (T19).
pub fn mfa_legacy_envelope(data: &[u8]) {
    if data.len() > MFA_FUZZ_INPUT_LIMIT {
        return;
    }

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
}

/// Exercises BookStack search query parsing, form-pair parsing, tag filter splitting, and caps (T11).
pub fn search_options(data: &[u8]) {
    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    for (signed_in, limits) in [(true, [10, 4, 8, 10]), (false, [5, 2, 4, 5])] {
        let opts = SearchOptions::parse(input, signed_in);
        for (actual, max) in opts.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let rendered = opts.to_string();
        let reparsed = SearchOptions::parse(&rendered, signed_in);
        for (actual, max) in reparsed.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let fields = opts.form_fields();
        let from_fields =
            SearchOptions::from_pairs(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())), signed_in);
        for (actual, max) in from_fields.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let raw_pairs: Vec<(&str, &str)> = input.lines().filter_map(|line| line.split_once('=')).collect();
        let from_raw = SearchOptions::from_pairs(raw_pairs, signed_in);
        for (actual, max) in from_raw.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let _ = opts.for_types(&[EntityType::Page, EntityType::Book]);
    }

    let (_, op, _) = SearchOptions::parse_tag_filter(input);
    assert!(matches!(op, "=" | "!=" | ">" | "<" | ">=" | "<=" | "LIKE"));
}

/// Exercises `PageIncludeParser` `{{@id#section}}` fragment expansion, cycle/depth bounds, and ID repair (T10).
pub fn page_includes(data: &[u8]) {
    const LIMIT: usize = 16 * 1024;
    if data.len() > LIMIT {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let _ = PageIncludeParser::blank(input);

    let mut parts = input.split('\0');
    let main_html = parts.next().unwrap_or("");
    let page2 = parts
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| r#"<h2 id="sec">Title</h2><ul id="list"><li>item {{@3}}</li></ul>"#.into());
    let page3 = parts
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| r#"<p id="sec">nested {{@2}} {{@4}}</p>"#.into());
    let page4 = parts
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| r#"<pre id="code">leaf</pre>"#.into());

    let cache = HashMap::from([
        (2u64, Some(page2)),
        (3u64, Some(page3)),
        (4u64, Some(page4)),
        (5u64, None),
    ]);

    if let Ok((rendered, _needed)) = PageIncludeParser::render_fragment(main_html, 1, &cache, LIMIT) {
        assert!(rendered.len() <= LIMIT);
        if let Ok(repaired) = PageIncludeParser::repair_ids(&rendered, LIMIT) {
            assert!(repaired.len() <= LIMIT);
        }
    }
}

/// Exercises `CrossLinkParser` anchor extraction, permalink/slug parsing, and link rewriting (T10).
pub fn cross_links(data: &[u8]) {
    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let root_parser = CrossLinkParser::default();
    let mounted_parser =
        OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", "https://wiki.example.test/kb")])
            .map(|cfg| CrossLinkParser::from_config(&cfg))
            .unwrap_or_default();

    let paths = HashMap::from([
        (CrossLinkTarget::Permalink(42), CrossLinkTarget::Permalink(99)),
        (
            CrossLinkTarget::Shelf("old-shelf".into()),
            CrossLinkTarget::Shelf("new-shelf".into()),
        ),
        (
            CrossLinkTarget::Book("old-book".into()),
            CrossLinkTarget::Book("new-book".into()),
        ),
        (
            CrossLinkTarget::Child {
                book: "old-book".into(),
                kind: EntityType::Page,
                slug: "old-page".into(),
            },
            CrossLinkTarget::Child {
                book: "new-book".into(),
                kind: EntityType::Page,
                slug: "new-page".into(),
            },
        ),
    ]);

    for parser in [&root_parser, &mounted_parser] {
        let _ = parser.parse_target(input);
        for href in parser.links(input) {
            assert!(parser.parse_target(&href).is_some());
        }
        let _ = parser.rewrite_html_links(input, &paths);
        let _ = parser.rewrite_markdown_links(input, &paths);
    }
}

/// Exercises `ZipExportReader::validate` on untrusted ZIP bytes and returns `true` when accepted (T17).
pub fn zip_import_reader(data: &[u8]) -> bool {
    const UPLOAD_LIMIT: u64 = 32 * 1024;
    if data.len() > 64 * 1024 {
        return false;
    }
    match ZipExportReader::validate(data, UPLOAD_LIMIT) {
        Ok(reader) => {
            let count = usize::from(reader.data.book.is_some())
                + usize::from(reader.data.chapter.is_some())
                + usize::from(reader.data.page.is_some());
            assert_eq!(count, 1);
            true
        }
        Err(_) => false,
    }
}

/// Exercises RFC 9110 `Range`/`If-Range`, `WebSafeMimeSniffer`, and RFC 5987 `Content-Disposition` (T9).
pub fn http_range_mime(data: &[u8]) {
    if data.len() > 16 * 1024 {
        return;
    }

    let sniffed = sniff_prefix(data);
    assert!(!matches!(
        sniffed.mime,
        "text/html"
            | "image/svg+xml"
            | "application/xhtml+xml"
            | "text/xml"
            | "application/xml"
            | "application/javascript"
            | "text/javascript"
    ));
    if matches!(
        sniffed.mime,
        "application/octet-stream" | "text/plain" | "application/json"
    ) {
        assert!(!sniffed.inline);
    }

    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };

    let mut lines = text.split('\n');
    let range_hdr = lines.next().unwrap_or("");
    let if_range = lines.next().filter(|s| !s.is_empty());
    let filename = lines.next().unwrap_or(text);
    let len = lines
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(1024);

    let meta = ObjectMeta {
        len,
        etag: Some("\"fixture-etag\"".into()),
        last_modified: Some("Sun, 06 Nov 1994 08:49:37 GMT".into()),
    };
    let response_date = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_779);

    for cond in [None, if_range] {
        let selected = select_range(&meta, Some(range_hdr), cond, response_date);
        if let ByteRange::Partial(start, end) = selected {
            assert!(start <= end);
            assert!(end < meta.len);
        }
    }

    for inline in [false, true] {
        let header = disposition(filename, inline);
        assert!(!header.contains(['\r', '\n', '\0']));
        assert!(header.contains("filename=\""));
        assert!(header.contains("filename*=UTF-8''"));
    }
}

/// Exercises REST API `ListingQuery` parsing and allowlisted SQL `QueryBuilder` output (T13).
pub fn listing_query(data: &[u8]) {
    const SPEC: ListingSpec = ListingSpec {
        fields: &[
            ("id", "e.id"),
            ("name", "e.name"),
            ("slug", "e.slug"),
            ("created_at", "e.created_at"),
            ("updated_at", "e.updated_at"),
        ],
        filterable_fields: Some(&[("id", "e.id"), ("name", "e.name"), ("created_at", "e.created_at")]),
    };

    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(config) = OxShelfConfig::from_pairs([
        ("APP_ENV", "local"),
        ("API_DEFAULT_ITEM_COUNT", "25"),
        ("API_MAX_ITEM_COUNT", "100"),
    ]) else {
        return;
    };

    let decoded_pairs: Vec<(String, String)> = url::form_urlencoded::parse(data)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let listing = ListingQuery::parse(
        &config,
        &SPEC,
        decoded_pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    );
    assert!((1..=100).contains(&listing.count));

    let mut qb = QueryBuilder::new("SELECT e.id FROM entities e WHERE 1=1");
    listing.push_filters(&mut qb);
    listing.push_page(&mut qb);
    let sql = qb.sql();
    assert!(sql.starts_with("SELECT e.id FROM entities e WHERE 1=1"));
    assert!(sql.contains(" ORDER BY e."));
    assert!(sql.ends_with(" LIMIT ? OFFSET ?"));

    if let Ok(text) = std::str::from_utf8(data) {
        let raw_pairs: Vec<(&str, &str)> = text.split('&').filter_map(|pair| pair.split_once('=')).collect();
        let raw_listing = ListingQuery::parse(&config, &SPEC, raw_pairs);
        assert!((1..=100).contains(&raw_listing.count));
        let mut raw_qb = QueryBuilder::new("SELECT e.id FROM entities e WHERE 1=1");
        raw_listing.push_filters(&mut raw_qb);
        raw_listing.push_page(&mut raw_qb);
        let raw_sql = raw_qb.sql();
        assert!(raw_sql.contains(" ORDER BY e."));
        assert!(raw_sql.ends_with(" LIMIT ? OFFSET ?"));
    }
}

/// Exercises `SsrUrlValidator` pattern matching, shared resolved-socket validation, and redirects (T14).
pub fn ssr_url_validator(data: &[u8]) {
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
    let mixed_ips = [
        IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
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
            if let Ok((url, sockets)) = validator.validate_url_with_ips(candidate, https_only, &public_ips) {
                let port = url.port_or_known_default().unwrap_or(80);
                match url.host() {
                    Some(url::Host::Ipv4(ip)) => assert_eq!(sockets, vec![SocketAddr::new(ip.into(), port)]),
                    Some(url::Host::Ipv6(ip)) => assert_eq!(sockets, vec![SocketAddr::new(ip.into(), port)]),
                    Some(url::Host::Domain(_)) => {
                        let expected: Vec<_> =
                            public_ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
                        assert_eq!(sockets, expected);
                    }
                    None => panic!("validated URL missing host: {url}"),
                }
            }
            let _ = validator.validate_url_with_ips(candidate, https_only, &mixed_ips);
            let _ = validator.validate_url_with_ips(candidate, https_only, &private_ips);
            let _ = validator.validate_url_with_ips(candidate, https_only, &[]);
        }
    }

    // Wildcard patterns with allow_internal=false must reject empty answers and any mixed/private IPs.
    let wildcard = SsrUrlValidator::new("*", false);
    for ips in [&private_ips[..], &mixed_ips[..]] {
        if let Ok((url, sockets)) = wildcard.validate_url_with_ips(candidate, false, ips) {
            match url.host() {
                Some(url::Host::Ipv4(ip)) => assert!(SsrUrlValidator::is_public_ip(IpAddr::V4(ip))),
                Some(url::Host::Ipv6(ip)) => assert!(SsrUrlValidator::is_public_ip(IpAddr::V6(ip))),
                _ => panic!("wildcard accepted domain with non-public IPs: {url} -> {sockets:?}"),
            }
        }
    }
    if let Ok((url, _)) = wildcard.validate_url_with_ips(candidate, false, &[]) {
        assert!(
            matches!(url.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))),
            "wildcard accepted domain with empty DNS answer: {url}"
        );
    } else if matches!(
        wildcard.validate_url_pattern(candidate, false),
        Ok((ref url, _)) if matches!(url.host(), Some(url::Host::Domain(_)))
    ) {
        assert!(matches!(
            wildcard.validate_url_with_ips(candidate, false, &[]),
            Err(SsrError::Dns)
        ));
    }

    if let Ok(ip) = candidate.trim().parse::<IpAddr>() {
        let _ = SsrUrlValidator::is_public_ip(ip);
    }
}

/// Exercises `GroupSyncService` group normalization, escaped-comma splitting, and role matching (T24).
pub fn group_sync_matching(data: &[u8]) {
    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let mut lines = input.split('\n');
    let external_auth_id = lines.next().unwrap_or("");
    let display_name = lines.next();
    let groups: Vec<String> = lines.map(normalize_group_name).collect();

    for group in &groups {
        assert!(!group.bytes().any(|b| b == b' ' || b.is_ascii_uppercase()));
    }

    let parsed = parse_role_external_auth_id(external_auth_id);
    assert!(!parsed.is_empty());
    for entry in &parsed {
        assert!(!entry.bytes().any(|b| b.is_ascii_uppercase()));
    }

    let _ = role_matches_group_names(external_auth_id, display_name, &groups);
    let _ = role_matches_group_names("", display_name, &groups);
    let _ = role_matches_group_names("0", display_name, &groups);
}

/// Exercises `OxShelfConfig` `APP_URL` mount validation, login-redirect origin confinement,
/// CSP source filtering, and `intended`/`_return` redirect confinement (T7).
pub fn url_mount_confinement(data: &[u8]) {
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
        let login_location = format!("{mount}/login");
        assert!(!login_location.starts_with("//"));
        let resolved = match config.app_url().join(&login_location) {
            Ok(resolved) => resolved,
            Err(error) => panic!(
                "accepted APP_URL {} failed to join login redirect {login_location}: {error}",
                config.app_url()
            ),
        };
        assert_eq!(resolved.origin(), config.app_url().origin());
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
}

/// Exercises the export passive-SVG sanitizer (`oxshelf_core::exports::svg::sanitize`)
/// and asserts that parsed elements, attributes, and URL-bearing properties contain no
/// active markup, DTDs, foreign objects, or remote URLs.
pub fn svg_sanitizer(data: &[u8]) {
    let _ = svg_sanitizer_accepts(data);
}

/// Exercises the export passive-SVG sanitizer, asserts all passive-output invariants,
/// and returns `true` when the input produced a sanitized SVG document.
///
/// ```
/// assert!(oxshelf_core::fuzzing::svg_sanitizer_accepts(
///     br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4"/></svg>"#
/// ));
/// assert!(!oxshelf_core::fuzzing::svg_sanitizer_accepts(b"<html></html>"));
/// ```
pub fn svg_sanitizer_accepts(data: &[u8]) -> bool {
    if data.len() > 256 * 1024 {
        return false;
    }
    if let Some(clean) = crate::exports::sanitize_svg(data) {
        assert!(clean.len() <= 1024 * 1024);
        let text = match std::str::from_utf8(&clean) {
            Ok(text) => text,
            Err(error) => panic!("sanitized SVG is not valid UTF-8: {error}"),
        };
        assert!(text.starts_with("<svg"));
        assert!(text.ends_with("</svg>"));
        let doc = match roxmltree::Document::parse(text) {
            Ok(doc) => doc,
            Err(error) => panic!("sanitized SVG must remain well-formed XML: {error}"),
        };
        let root = doc.root_element();
        assert_eq!(root.tag_name().name(), "svg");
        assert_eq!(root.tag_name().namespace(), Some("http://www.w3.org/2000/svg"));
        for node in doc.descendants() {
            assert!(
                !node.is_pi() && !node.is_comment(),
                "sanitized SVG must not retain comments or processing instructions"
            );
            if !node.is_element() {
                continue;
            }
            assert_eq!(
                node.tag_name().namespace(),
                Some("http://www.w3.org/2000/svg"),
                "sanitized SVG retained non-SVG namespace on <{}>",
                node.tag_name().name()
            );
            let tag = node.tag_name().name();
            assert!(
                matches!(
                    tag,
                    "svg"
                        | "g"
                        | "path"
                        | "rect"
                        | "circle"
                        | "ellipse"
                        | "line"
                        | "polyline"
                        | "polygon"
                        | "text"
                        | "tspan"
                        | "title"
                        | "desc"
                        | "defs"
                        | "linearGradient"
                        | "radialGradient"
                        | "stop"
                        | "clipPath"
                        | "mask"
                        | "pattern"
                        | "symbol"
                        | "use"
                ),
                "sanitized SVG retained disallowed element <{tag}>"
            );
            for attr in node.attributes() {
                assert!(
                    attr.namespace().is_none(),
                    "sanitized SVG retained namespaced attribute {:?}:{}",
                    attr.namespace(),
                    attr.name()
                );
                let name = attr.name();
                let lower_name = name.to_ascii_lowercase();
                assert!(
                    !lower_name.starts_with("on") && lower_name != "style",
                    "sanitized SVG retained active attribute {name:?}"
                );
                if name == "href" {
                    assert_eq!(tag, "use", "only <use> may carry href");
                    assert!(
                        is_valid_svg_local_fragment(attr.value()),
                        "sanitized <use href> must be a non-empty local fragment, got {:?}",
                        attr.value()
                    );
                }
                if matches!(name, "fill" | "stroke" | "mask" | "clip-path" | "stop-color") {
                    assert!(
                        is_valid_svg_passive_paint(attr.value()),
                        "sanitized paint {name} retained non-passive value {:?}",
                        attr.value()
                    );
                }
            }
        }
        return true;
    }
    false
}

fn is_valid_svg_local_fragment(value: &str) -> bool {
    value.strip_prefix('#').is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
    })
}

fn is_valid_svg_passive_paint(value: &str) -> bool {
    let trimmed = value.trim();
    if let Some(inner) = trimmed
        .strip_prefix("url(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return is_valid_svg_local_fragment(inner);
    }
    if let Some(hex) = trimmed.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some((prefix, rest)) = trimmed.split_once('(') {
        if !matches!(prefix, "rgb" | "rgba" | "hsl" | "hsla") {
            return false;
        }
        return rest.strip_suffix(')').is_some_and(|args| {
            let parts: Vec<&str> = args.split('/').collect();
            if parts.len() > 2 {
                return false;
            }
            let mut count = 0usize;
            for (idx, part) in parts.iter().enumerate() {
                let mut tokens = 0usize;
                for token in part.split(|c: char| c.is_ascii_whitespace() || c == ',') {
                    if token.is_empty() {
                        continue;
                    }
                    let token = token
                        .strip_prefix('+')
                        .or_else(|| token.strip_prefix('-'))
                        .unwrap_or(token);
                    let token = token.strip_suffix('%').unwrap_or(token);
                    let mut dots = 0usize;
                    let mut digits = 0usize;
                    for b in token.bytes() {
                        if b.is_ascii_digit() {
                            digits += 1;
                        } else if b == b'.' {
                            dots += 1;
                        } else {
                            return false;
                        }
                    }
                    if digits == 0 || dots > 1 {
                        return false;
                    }
                    tokens += 1;
                }
                if idx == 0 && !(3..=4).contains(&tokens) {
                    return false;
                }
                if idx == 1 && (tokens != 1 || count != 3) {
                    return false;
                }
                count += tokens;
            }
            (3..=4).contains(&count)
        });
    }
    !trimmed.is_empty()
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Exercises validation and all projections for an arbitrary ProseMirror input.
///
/// ```
/// oxshelf_core::fuzzing::doc_validate_render(br#"{"type":"doc"}"#);
/// ```
pub fn doc_validate_render(data: &[u8]) {
    if let Ok(doc) = crate::doc::parse_and_validate(data) {
        let _ = crate::doc::render_plain_text(&doc);
        let _ = crate::doc::render_markdown(&doc);
        if let Ok(html) = crate::doc::render_html(&doc) {
            assert_safe_doc_html(&html);
            assert_eq!(crate::doc::render_html(&doc).ok().as_deref(), Some(html.as_str()));
        }
    }
}

/// Exercises conversions from arbitrary UTF-8 legacy content and verifies
/// that repeated editor round trips cannot introduce executable markup.
///
/// ```
/// oxshelf_core::fuzzing::doc_roundtrip(b"# Notes");
/// ```
pub fn doc_roundtrip(data: &[u8]) {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    for result in [crate::doc::from_html(input), crate::doc::from_markdown(input)] {
        assert_eq!(result.lossless, result.warnings.is_empty());
        assert!(crate::doc::validate(result.doc.as_json()).is_ok());
        if let Ok(html) = crate::doc::render_html(&result.doc) {
            assert_safe_doc_html(&html);
            let second = crate::doc::from_html(&html);
            assert!(crate::doc::validate(second.doc.as_json()).is_ok());
            if let Ok(second_html) = crate::doc::render_html(&second.doc) {
                assert_safe_doc_html(&second_html);
            }
        }
    }
}

fn assert_safe_doc_html(html: &str) {
    assert!(html.len() <= 4 * 1024 * 1024);
    let dom = dom_query::Document::fragment(html);
    assert!(
        dom.select("script,iframe,object,embed,form,svg,math,style,base,meta,link")
            .nodes()
            .is_empty()
    );
    for node in dom.select("*").nodes() {
        for attr in node.attrs() {
            let name: &str = attr.name.local.as_ref();
            assert!(!name.starts_with("on"));
            assert!(!matches!(
                name,
                "style" | "srcdoc" | "srcset" | "action" | "formaction"
            ));
            if matches!(name, "href" | "src") {
                let url = attr.value.trim().to_ascii_lowercase();
                assert!(!url.starts_with("//"));
                assert!(
                    url.starts_with(['/', '#'])
                        || ["https://", "http://", "mailto:"]
                            .iter()
                            .any(|prefix| url.starts_with(prefix))
                );
            }
        }
        if node.node_name().is_some_and(|n| n.as_ref() == "input") {
            assert!(node.has_attr("disabled"));
            assert!(node.attr("type").is_some_and(|t| t.as_ref() == "checkbox"));
        }
    }
}

/// Exercises organization pin parsing and classifies a membership for a fixed test identity.
///
/// ```
/// use oxshelf_core::{access::github_org::Membership, fuzzing};
/// assert_eq!(fuzzing::github_membership(b"null"), Membership::Unverified);
/// ```
pub fn github_membership(data: &[u8]) -> crate::access::github_org::Membership {
    use crate::access::github_org::{Membership, Organization};

    if let Ok(raw) = std::str::from_utf8(data) {
        let _ = Organization::parse_list(raw);
    }
    Organization::parse_list("acme-docs:1000001")
        .ok()
        .and_then(|pins| pins.into_iter().next())
        .map_or(Membership::Unverified, |pin| {
            pin.membership(200, data, Some(9007199254740993))
        })
}

/// Exercises verified primary email parsing, including consistency with the driver email.
///
/// ```
/// assert!(!oxshelf_core::fuzzing::github_emails(b"[]"));
/// ```
pub fn github_emails(data: &[u8]) -> bool {
    use crate::access::github_org::verified_email;

    let _ = verified_email(data, Some("jane@example.test"));
    verified_email(data, None).is_ok()
}

/// Exercises sign-in code parsing and verification against a fixed test key and time.
///
/// ```
/// assert!(!oxshelf_core::fuzzing::sign_in_code(b"invalid"));
/// ```
pub fn sign_in_code(data: &[u8]) -> bool {
    std::str::from_utf8(data).is_ok_and(|code| {
        crate::access::sign_in_code::verify(b"oxshelf fuzz fixture key 0123456", code, 100).is_ok()
    })
}

/// Exercises metadata splitting, bounded YAML conversion and wiki field validation (T40).
///
/// ~~~
/// oxshelf_core::fuzzing::mirror_front_matter(b"---\nid: guide\n---\n# Guide");
/// ~~~
pub fn mirror_front_matter(data: &[u8]) {
    use crate::mirror::{front_matter, scan::MAX_MARKDOWN_BYTES};
    if data.len() > MAX_MARKDOWN_BYTES {
        return;
    }
    if let Ok(parsed) = front_matter::parse("guide.md", data, "id") {
        assert!(crate::knowledge_graph::validate_frontmatter(&parsed.extra).is_ok());
        assert!(parsed.body.len() <= data.len());
        assert!(parsed.tags.len() <= 50);
        if let Some(identity) = parsed.identity {
            assert!(identity.starts_with("id:"));
            assert!((4..=203).contains(&identity.len()));
        }
    }
}

/// Exercises metadata, anchors, relative links and wiki purification together (T40).
///
/// ~~~
/// oxshelf_core::fuzzing::mirror_document(b"# Guide\n\n[Topic](topic.md#sample)");
/// ~~~
pub fn mirror_document(data: &[u8]) {
    use crate::mirror::{
        front_matter,
        render::{self, Anchors, BaseUrls, LinkReport, Target},
        scan::{FolderIndex, MAX_HTML_BYTES, MAX_MARKDOWN_BYTES, MarkdownFile},
    };
    if data.len() > MAX_MARKDOWN_BYTES {
        return;
    }
    let Ok(parsed) = front_matter::parse("guide.md", data, "id") else {
        return;
    };
    let Ok(page) = render::prepare("guide.md", parsed.body, parsed.title.as_deref()) else {
        return;
    };
    assert!(
        page.anchors
            .values()
            .all(|id| crate::mirror::slug::encode_id(id) == *id)
    );
    let mut index = FolderIndex::default();
    index.markdown.insert(
        "topic.md".into(),
        MarkdownFile {
            bytes: Vec::new(),
            hash: [0; 32],
        },
    );
    index.markdown.insert(
        "guide.md".into(),
        MarkdownFile {
            bytes: Vec::new(),
            hash: [0; 32],
        },
    );
    index.files.insert("sample.png".into());
    let Ok(base) = BaseUrls::new(Some("https://assets.example.test/manual/"), None) else {
        return;
    };
    let anchors = Anchors::from([("sample".into(), "sample".into())]);
    let resolver = |path: &str| match path {
        "topic.md" => Some(Target::page("/mount/link/2".into(), &anchors)),
        "guide.md" => Some(Target::page("/mount/link/1".into(), &page.anchors)),
        _ => None,
    };
    if let Ok(html) = render::rewrite(
        "guide.md",
        "",
        &page,
        &index,
        &base,
        resolver,
        &mut LinkReport::default(),
    ) {
        assert!(html.len() <= MAX_HTML_BYTES);
    }
}

/// Compares unrepaired fragments across sanitizer paths and checks that accepted
/// batched fragments read back as the same bytes.
///
/// ~~~
/// oxshelf_core::fuzzing::wiki_purifier_batches(b"<p id='section'>One</p><p id='section'>Two</p>");
/// ~~~
pub fn wiki_purifier_batches(data: &[u8]) {
    use crate::entities::{
        ContentOptions, purify_wiki_unbatched, purify_wiki_with_test_limit, wiki_parses_without_repairs,
    };

    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let unrepaired = wiki_parses_without_repairs(input);
    let single = purify_wiki_unbatched(input);
    // Small seeds can force boundaries, and a single enclosing block can
    // legitimately exceed these artificial limits even when one call fits.
    for nodes in [3, 18] {
        if let Ok(split) = purify_wiki_with_test_limit(input, nodes) {
            if unrepaired {
                assert!(matches!(&single, Ok(html) if html == &split));
            }
            // The input can fit the artificial limit, in which case a write
            // can keep the original transport serialization.
            if dom_query::Document::fragment(input)
                .html_root()
                .descendants_it()
                .count()
                > nodes
            {
                assert!(matches!(ContentOptions::prepare_for_read(&split), Ok(read) if read == split));
            }
        }
    }
}
