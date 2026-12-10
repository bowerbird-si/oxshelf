//! Deterministic CI replay of all committed fuzz seed corpora in `fuzz/corpus/`.
//!
//! Runs under standard `cargo test --workspace` on stable Rust and invokes the exact
//! shared exercise functions in `oxshelf_core::fuzzing` that `fuzz/fuzz_targets/` run.

#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use oxshelf_core::{
    access::mfa::{AppKeyEncrypter, MAX_MFA_ENVELOPE_BYTES, parse_php_serialized_string},
    config::AppKey,
    fuzzing,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const EXPECTED_TARGETS: [&str; 14] = [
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
    "svg_sanitizer",
    "wikilinks",
    "doc_validate_render",
    "doc_roundtrip",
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
    let mut decrypted_totp = 0usize;
    let mut decrypted_codes = 0usize;

    for (_name, data) in load_corpus("mfa_legacy_envelope")? {
        fuzzing::mfa_legacy_envelope(&data);
        if let Ok(text) = std::str::from_utf8(&data) {
            if enc.decrypt_totp(7, text).is_ok() {
                decrypted_totp += 1;
            }
            if enc.decrypt_backup_codes(7, text).is_ok() {
                decrypted_codes += 1;
            }
        }
    }
    assert!(
        decrypted_totp >= 1,
        "expected at least one valid legacy TOTP seed"
    );
    assert!(
        decrypted_codes >= 1,
        "expected at least one valid legacy backup-codes seed"
    );

    // Exercise an input just above MAX_MFA_ENVELOPE_BYTES (still within MFA_FUZZ_INPUT_LIMIT)
    // and an oversized input above MFA_FUZZ_INPUT_LIMIT.
    let over_envelope = format!(
        "s:{}:\"{}\";",
        MAX_MFA_ENVELOPE_BYTES + 1,
        "a".repeat(MAX_MFA_ENVELOPE_BYTES + 1)
    );
    assert!(over_envelope.len() > MAX_MFA_ENVELOPE_BYTES);
    assert!(over_envelope.len() <= fuzzing::MFA_FUZZ_INPUT_LIMIT);
    assert!(parse_php_serialized_string(over_envelope.as_bytes()).is_err());
    fuzzing::mfa_legacy_envelope(over_envelope.as_bytes());
    fuzzing::mfa_legacy_envelope(&vec![b'x'; fuzzing::MFA_FUZZ_INPUT_LIMIT + 64]);
    Ok(())
}

#[test]
fn replay_search_options_corpus() -> TestResult {
    for (_name, data) in load_corpus("search_options")? {
        fuzzing::search_options(&data);
    }
    Ok(())
}

#[test]
fn replay_page_includes_corpus() -> TestResult {
    for (_name, data) in load_corpus("page_includes")? {
        fuzzing::page_includes(&data);
    }
    Ok(())
}

#[test]
fn replay_cross_links_corpus() -> TestResult {
    for (_name, data) in load_corpus("cross_links")? {
        fuzzing::cross_links(&data);
    }
    Ok(())
}

#[test]
fn replay_zip_import_reader_corpus() -> TestResult {
    let expected: BTreeMap<&str, bool> = BTreeMap::from([
        ("01_valid_page.zip", true),
        ("02_valid_book_media.zip", true),
        ("03_zip_slip.zip", false),
        ("04_symlink.zip", false),
        ("05_bad_mime_and_link.zip", false),
        ("06_duplicate_ids.zip", false),
        ("07_multiple_roots.zip", false),
        ("08_not_a_zip.bin", false),
    ]);
    let mut seen = BTreeSet::new();
    for (name, data) in load_corpus("zip_import_reader")? {
        let accepted = fuzzing::zip_import_reader(&data);
        let want = expected
            .get(name.as_str())
            .copied()
            .ok_or_else(|| io::Error::other(format!("unexpected ZIP seed without assertion: {name}")))?;
        assert_eq!(
            accepted, want,
            "ZIP seed {name}: expected accepted={want}, got {accepted}"
        );
        seen.insert(name);
    }
    assert_eq!(seen.len(), expected.len(), "missing expected ZIP corpus seeds");
    Ok(())
}

#[test]
fn replay_http_range_mime_corpus() -> TestResult {
    for (_name, data) in load_corpus("http_range_mime")? {
        fuzzing::http_range_mime(&data);
    }
    Ok(())
}

#[test]
fn replay_listing_query_corpus() -> TestResult {
    for (_name, data) in load_corpus("listing_query")? {
        fuzzing::listing_query(&data);
    }
    Ok(())
}

#[test]
fn replay_ssr_url_validator_corpus() -> TestResult {
    for (_name, data) in load_corpus("ssr_url_validator")? {
        fuzzing::ssr_url_validator(&data);
    }
    Ok(())
}

#[test]
fn replay_group_sync_matching_corpus() -> TestResult {
    for (_name, data) in load_corpus("group_sync_matching")? {
        fuzzing::group_sync_matching(&data);
    }
    Ok(())
}

#[test]
fn replay_url_mount_confinement_corpus() -> TestResult {
    for (_name, data) in load_corpus("url_mount_confinement")? {
        fuzzing::url_mount_confinement(&data);
    }
    Ok(())
}

#[test]
fn replay_svg_sanitizer_corpus() -> TestResult {
    for (_name, data) in load_corpus("svg_sanitizer")? {
        fuzzing::svg_sanitizer(&data);
    }
    Ok(())
}

#[test]
fn replay_wikilinks_corpus() -> TestResult {
    for (_name, data) in load_corpus("wikilinks")? {
        if let Ok(input) = std::str::from_utf8(&data) {
            let links = oxshelf_core::knowledge_graph::parse_wikilinks(input);
            assert!(links.len() <= 256);
            for link in links {
                assert!(!link.page_name().is_empty());
                assert!(link.raw_target().len() <= 512);
            }
        }
    }
    Ok(())
}

#[test]
fn replay_doc_validate_render_corpus() -> TestResult {
    for (_, data) in load_corpus("doc_validate_render")? {
        fuzzing::doc_validate_render(&data);
    }
    Ok(())
}

#[test]
fn replay_doc_roundtrip_corpus() -> TestResult {
    for (_, data) in load_corpus("doc_roundtrip")? {
        fuzzing::doc_roundtrip(&data);
    }
    Ok(())
}
