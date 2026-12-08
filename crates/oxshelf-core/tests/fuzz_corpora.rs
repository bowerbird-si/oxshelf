//! Deterministic CI replay of all committed fuzz seed corpora in `fuzz/corpus/`.
//!
//! Runs under standard `cargo test --workspace` on stable Rust so every committed seed
//! exercises its target parser and security invariants on every PR.

#![forbid(unsafe_code)]

use std::{
    collections::{BTreeSet, HashMap},
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use oxshelf_core::{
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
    ssr::SsrUrlValidator,
};
use sqlx::{MySql, QueryBuilder};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const EXPECTED_TARGETS: [&str; 10] = [
    "mfa_legacy_envelope",
    "search_options",
    "page_includes",
    "cross_links",
    "zip_import_reader",
    "http_range_mime",
    "listing_query",
    "ssr_url_validator",
    "group_sync_matching",
    "url_mount_confinement",
];

fn fuzz_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz")
}

fn load_corpus(target: &str) -> TestResult<Vec<(String, Vec<u8>)>> {
    let dir = fuzz_root().join("corpus").join(target);
    assert!(dir.is_dir(), "missing corpus directory {}", dir.display());
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = fs::read(&path)?;
            assert!(!bytes.is_empty(), "seed {} is empty", path.display());
            entries.push((name, bytes));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(
        entries.len() >= 6,
        "expected at least 6 seeds for {target}, found {}",
        entries.len()
    );
    Ok(entries)
}

#[test]
fn fuzz_targets_and_corpora_inventory_match() -> TestResult {
    let targets_dir = fuzz_root().join("fuzz_targets");
    let mut discovered = BTreeSet::new();
    for entry in fs::read_dir(&targets_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| io::Error::other("non-UTF-8 fuzz target filename"))?;
            discovered.insert(stem.to_owned());
        }
    }
    let expected: BTreeSet<String> = EXPECTED_TARGETS.into_iter().map(str::to_owned).collect();
    assert_eq!(discovered, expected);
    for target in EXPECTED_TARGETS {
        let _ = load_corpus(target)?;
    }
    Ok(())
}

#[test]
fn replay_mfa_legacy_envelope_corpus() -> TestResult {
    let key = AppKey::from_bytes(*b"0123456789abcdef0123456789abcdef");
    let enc = AppKeyEncrypter::new(&key);
    let legacy = LegacyMfaReader::new(&key);
    let sample_codes = [
        "abcde-12345".to_owned(),
        "fghij-67890".to_owned(),
        "klmno-abcde".to_owned(),
    ];

    let mut decrypted_totp = 0usize;
    let mut decrypted_codes = 0usize;
    for (_name, data) in load_corpus("mfa_legacy_envelope")? {
        if let Ok(parsed) = parse_php_serialized_string(&data) {
            assert!(parsed.len() <= MAX_MFA_ENVELOPE_BYTES);
            assert!(data.starts_with(b"s:"));
            assert!(data.ends_with(b"\";"));
        }
        let Ok(text) = std::str::from_utf8(&data) else {
            continue;
        };
        let _ = legacy.decrypt_raw(text);
        let _ = legacy.read_php_string(text);
        if let Ok((totp, _)) = enc.decrypt_totp(7, text) {
            assert!(validate_totp_secret(totp.secret()).is_ok());
            assert!(!format!("{totp:?}").contains(totp.secret()));
            decrypted_totp += 1;
        }
        if let Ok((codes, _)) = enc.decrypt_backup_codes(7, text) {
            assert!(codes.codes().len() <= BackupCodeService::CODE_COUNT);
            for code in codes.codes() {
                assert!(is_valid_backup_code(code));
                assert!(!format!("{codes:?}").contains(code));
            }
            decrypted_codes += 1;
        }
        let _ = validate_totp_secret(text);
        let _ = is_valid_backup_code(text);
        let _ = BackupCodeService::clean_input_code(text);
        let _ = BackupCodeService::find_matching_index(text, &sample_codes);
        let _ = TotpService::verify_code_newer_at("JBSWY3DPEHPK3PXP", text, Some(100), 300_000);
    }
    assert!(
        decrypted_totp >= 1,
        "expected at least one valid legacy TOTP seed"
    );
    assert!(
        decrypted_codes >= 1,
        "expected at least one valid legacy backup-codes seed"
    );
    Ok(())
}

#[test]
fn replay_search_options_corpus() -> TestResult {
    for (_name, data) in load_corpus("search_options")? {
        let Ok(input) = std::str::from_utf8(&data) else {
            continue;
        };
        for (signed_in, limits) in [(true, [10, 4, 8, 10]), (false, [5, 2, 4, 5])] {
            let opts = SearchOptions::parse(input, signed_in);
            for (actual, max) in opts.counts().into_iter().zip(limits) {
                assert!(actual <= max);
            }
            let rendered = opts.to_string();
            for (actual, max) in SearchOptions::parse(&rendered, signed_in)
                .counts()
                .into_iter()
                .zip(limits)
            {
                assert!(actual <= max);
            }
            let fields = opts.form_fields();
            let from_fields =
                SearchOptions::from_pairs(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())), signed_in);
            for (actual, max) in from_fields.counts().into_iter().zip(limits) {
                assert!(actual <= max);
            }
            let raw_pairs: Vec<(&str, &str)> =
                input.lines().filter_map(|line| line.split_once('=')).collect();
            let from_raw = SearchOptions::from_pairs(raw_pairs, signed_in);
            for (actual, max) in from_raw.counts().into_iter().zip(limits) {
                assert!(actual <= max);
            }
            let _ = opts.for_types(&[EntityType::Page, EntityType::Book]);
        }
        let (_, op, _) = SearchOptions::parse_tag_filter(input);
        assert!(matches!(op, "=" | "!=" | ">" | "<" | ">=" | "<=" | "LIKE"));
    }
    Ok(())
}

#[test]
fn replay_page_includes_corpus() -> TestResult {
    const LIMIT: usize = 16 * 1024;
    for (_name, data) in load_corpus("page_includes")? {
        let Ok(input) = std::str::from_utf8(&data) else {
            continue;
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
        if let Ok((rendered, _)) = PageIncludeParser::render_fragment(main_html, 1, &cache, LIMIT) {
            assert!(rendered.len() <= LIMIT);
            if let Ok(repaired) = PageIncludeParser::repair_ids(&rendered, LIMIT) {
                assert!(repaired.len() <= LIMIT);
            }
        }
    }
    Ok(())
}

#[test]
fn replay_cross_links_corpus() -> TestResult {
    let root_parser = CrossLinkParser::default();
    let mounted_cfg =
        OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", "https://wiki.example.test/kb")])?;
    let mounted_parser = CrossLinkParser::from_config(&mounted_cfg);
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

    for (_name, data) in load_corpus("cross_links")? {
        let Ok(input) = std::str::from_utf8(&data) else {
            continue;
        };
        for parser in [&root_parser, &mounted_parser] {
            let _ = parser.parse_target(input);
            for href in parser.links(input) {
                assert!(parser.parse_target(&href).is_some());
            }
            let _ = parser.rewrite_html_links(input, &paths);
            let _ = parser.rewrite_markdown_links(input, &paths);
        }
    }
    Ok(())
}

#[test]
fn replay_zip_import_reader_corpus() -> TestResult {
    let mut valid = 0usize;
    let mut rejected = 0usize;
    for (_name, data) in load_corpus("zip_import_reader")? {
        match ZipExportReader::validate(&data, 32 * 1024) {
            Ok(reader) => {
                let count = usize::from(reader.data.book.is_some())
                    + usize::from(reader.data.chapter.is_some())
                    + usize::from(reader.data.page.is_some());
                assert_eq!(count, 1);
                valid += 1;
            }
            Err(_) => {
                rejected += 1;
            }
        }
    }
    assert!(valid >= 2, "expected valid ZIP seeds");
    assert!(rejected >= 4, "expected adversarial rejected ZIP seeds");
    Ok(())
}

#[test]
fn replay_http_range_mime_corpus() -> TestResult {
    let response_date = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_779);
    for (_name, data) in load_corpus("http_range_mime")? {
        let sniffed = sniff_prefix(&data);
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

        let Ok(text) = std::str::from_utf8(&data) else {
            continue;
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
        for cond in [None, if_range] {
            if let ByteRange::Partial(start, end) = select_range(&meta, Some(range_hdr), cond, response_date)
            {
                assert!(start <= end && end < meta.len);
            }
        }
        for inline in [false, true] {
            let header = disposition(filename, inline);
            assert!(!header.contains(['\r', '\n', '\0']));
        }
    }
    Ok(())
}

#[test]
fn replay_listing_query_corpus() -> TestResult {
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
    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "local"),
        ("API_DEFAULT_ITEM_COUNT", "25"),
        ("API_MAX_ITEM_COUNT", "100"),
    ])?;

    for (_name, data) in load_corpus("listing_query")? {
        let decoded: Vec<(String, String)> = url::form_urlencoded::parse(&data)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let listing = ListingQuery::parse(
            &config,
            &SPEC,
            decoded.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        );
        assert!((1..=100).contains(&listing.count));
        let mut qb = QueryBuilder::<MySql>::new("SELECT e.id FROM entities e WHERE 1=1");
        listing.push_filters(&mut qb);
        listing.push_page(&mut qb);
        assert!(qb.sql().as_str().ends_with(" LIMIT ? OFFSET ?"));
    }
    Ok(())
}

#[test]
fn replay_ssr_url_validator_corpus() -> TestResult {
    let public_ips = [
        IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
    ];
    let private_ips = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];

    for (_name, data) in load_corpus("ssr_url_validator")? {
        let Ok(input) = std::str::from_utf8(&data) else {
            continue;
        };
        let mut lines = input.split('\n');
        let patterns = lines.next().unwrap_or("");
        let candidate = lines.next().unwrap_or(patterns);
        let redirect = lines.next().unwrap_or("");
        for allow_internal in [false, true] {
            let validator = SsrUrlValidator::new(patterns, allow_internal);
            for https_only in [false, true] {
                if let Ok((url, _)) = validator.validate_url_pattern(candidate, https_only) {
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
        let wildcard = SsrUrlValidator::new("*", false);
        if let Ok(url) = wildcard.validate_url_with_ips(candidate, false, &private_ips) {
            match url.host() {
                Some(url::Host::Ipv4(ip)) => assert!(SsrUrlValidator::is_public_ip(IpAddr::V4(ip))),
                Some(url::Host::Ipv6(ip)) => assert!(SsrUrlValidator::is_public_ip(IpAddr::V6(ip))),
                _ => return Err(io::Error::other(format!("wildcard accepted private IP for {url}")).into()),
            }
        }
    }
    Ok(())
}

#[test]
fn replay_group_sync_matching_corpus() -> TestResult {
    for (_name, data) in load_corpus("group_sync_matching")? {
        let Ok(input) = std::str::from_utf8(&data) else {
            continue;
        };
        let mut lines = input.split('\n');
        let ext_id = lines.next().unwrap_or("");
        let display_name = lines.next();
        let groups: Vec<String> = lines.map(normalize_group_name).collect();
        for g in &groups {
            assert!(!g.bytes().any(|b| b == b' ' || b.is_ascii_uppercase()));
        }
        let parsed = parse_role_external_auth_id(ext_id);
        assert!(!parsed.is_empty());
        for entry in &parsed {
            assert!(!entry.bytes().any(|b| b.is_ascii_uppercase()));
        }
        let _ = role_matches_group_names(ext_id, display_name, &groups);
        let _ = role_matches_group_names("", display_name, &groups);
        let _ = role_matches_group_names("0", display_name, &groups);
    }
    Ok(())
}

#[test]
fn replay_url_mount_confinement_corpus() -> TestResult {
    for (_name, data) in load_corpus("url_mount_confinement")? {
        let Ok(input) = std::str::from_utf8(&data) else {
            continue;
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
                assert!(safe.starts_with('/') && !safe.starts_with("//"));
                assert!(!safe.contains(['\\', '#']));
                assert!(!safe.chars().any(char::is_control));
                let raw_path = safe.split('?').next().unwrap_or("");
                assert!(relative_mount_path(mount, raw_path).is_some());
            }
        }
        for mount in ["", "/kb", "/team/wiki"] {
            let _ = relative_mount_path(mount, input);
            let _ = confine_redirect_target(mount, input);
        }
        if let Some(decoded) = decode_confined_path(input) {
            assert!(!decoded.contains(['\\', '%', '?', '#']));
            assert!(!decoded.contains("//"));
            assert!(!decoded.chars().any(char::is_control));
            assert!(!decoded.split('/').any(|seg| matches!(seg, "." | "..")));
        }
        let _ = csp_sources(input, &["'self'"]);
    }
    Ok(())
}
