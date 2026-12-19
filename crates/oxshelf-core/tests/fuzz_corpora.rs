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
    access::{
        group_sync::{normalize_group_name, role_matches_group_names},
        mfa::{AppKeyEncrypter, MAX_MFA_ENVELOPE_BYTES, OXSHELF_MFA_V1_PREFIX, parse_php_serialized_string},
    },
    config::AppKey,
    doc, fuzzing,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const EXPECTED_TARGETS: [&str; 20] = [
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
    "github_membership",
    "github_emails",
    "sign_in_code",
    "mirror_front_matter",
    "mirror_document",
    "wiki_purifier_batches",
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
    let mut legacy_totp = 0usize;
    let mut legacy_codes = 0usize;
    let mut v1_totp = 0usize;
    let mut v1_codes = 0usize;
    let mut saw_corrupt_v1 = false;

    for (name, data) in load_corpus("mfa_legacy_envelope")? {
        fuzzing::mfa_legacy_envelope(&data);
        if let Ok(text) = std::str::from_utf8(&data) {
            let is_v1 = text.starts_with(OXSHELF_MFA_V1_PREFIX);
            let totp_ok = enc.decrypt_totp(7, text).is_ok();
            let codes_ok = enc.decrypt_backup_codes(7, text).is_ok();
            if name == "09_v1_prefix_corrupt.txt" {
                saw_corrupt_v1 = true;
                assert!(!totp_ok && !codes_ok, "corrupt v1 seed must fail both decryptors");
            }
            if totp_ok {
                if is_v1 {
                    v1_totp += 1;
                } else {
                    legacy_totp += 1;
                }
            }
            if codes_ok {
                if is_v1 {
                    v1_codes += 1;
                } else {
                    legacy_codes += 1;
                }
            }
        }
    }
    assert!(saw_corrupt_v1, "missing corrupt v1 negative control");
    assert!(legacy_totp >= 1, "expected at least one valid legacy TOTP seed");
    assert!(
        legacy_codes >= 1,
        "expected at least one valid legacy backup-codes seed"
    );
    assert!(v1_totp >= 1, "expected at least one valid v1 TOTP seed");
    assert!(v1_codes >= 1, "expected at least one valid v1 backup-codes seed");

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
    let expected: BTreeMap<&str, bool> = BTreeMap::from([
        ("01_basic.txt", true),
        ("02_escaped_comma.txt", true),
        ("03_spaces_not_hyphenated.txt", false),
        ("04_numeric_strict.txt", true),
        ("05_unicode_turkish.txt", true),
        ("06_falsy_zero_fallback.txt", true),
        ("07_backslashes_and_nulls.txt", true),
        ("08_empty_and_commas.txt", true),
    ]);
    let mut seen = BTreeSet::new();
    for (name, data) in load_corpus("group_sync_matching")? {
        fuzzing::group_sync_matching(&data);
        let text = std::str::from_utf8(&data)?;
        let mut lines = text.split('\n');
        let ext_id = lines.next().unwrap_or("");
        let display_name = lines.next().unwrap_or("");
        let groups: Vec<String> = lines.map(normalize_group_name).collect();
        let matched = role_matches_group_names(ext_id, Some(display_name), &groups);
        let want = expected
            .get(name.as_str())
            .copied()
            .ok_or_else(|| io::Error::other(format!("unexpected group_sync seed: {name}")))?;
        assert_eq!(
            matched, want,
            "group_sync seed {name}: expected {want}, got {matched}"
        );
        seen.insert(name);
    }
    assert_eq!(seen.len(), expected.len());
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
    let expected: BTreeMap<&str, bool> = BTreeMap::from([
        ("01_valid_rect_gradient.svg", true),
        ("02_script_and_onload.svg", true),
        ("03_foreign_object_and_html.svg", true),
        ("04_doctype_entity_xxe.svg", false),
        ("05_deep_nesting.svg", false),
        ("06_external_use_and_style.svg", true),
        ("07_text_and_unicode.svg", true),
        ("08_not_svg_root.xml", false),
        ("09_passive_text_keywords.svg", true),
    ]);
    let mut seen = BTreeSet::new();
    for (name, data) in load_corpus("svg_sanitizer")? {
        let accepted = fuzzing::svg_sanitizer_accepts(&data);
        let want = expected
            .get(name.as_str())
            .copied()
            .ok_or_else(|| io::Error::other(format!("unexpected svg seed: {name}")))?;
        assert_eq!(
            accepted, want,
            "SVG seed {name}: expected accepted={want}, got {accepted}"
        );
        seen.insert(name);
    }
    assert_eq!(seen.len(), expected.len());
    Ok(())
}

#[test]
fn replay_wikilinks_corpus() -> TestResult {
    let expected_non_empty: BTreeMap<&str, bool> = BTreeMap::from([
        ("code-and-escapes", true),
        ("html-code-inline-close", true),
        ("html-code-ref-def", true),
        ("html-raw-text", true),
        ("multiline-html-code", true),
        ("multiline-inline-code", false),
        ("nested-openers", true),
        ("oversized-unicode", true),
        ("quoted-fence", false),
        ("unclosed-code", false),
        ("unicode-qualification", true),
    ]);
    let mut seen = BTreeSet::new();
    for (name, data) in load_corpus("wikilinks")? {
        let input = std::str::from_utf8(&data)?;
        let links = oxshelf_core::knowledge_graph::parse_wikilinks(input);
        assert!(links.len() <= 256);
        for link in &links {
            assert!(!link.page_name().is_empty());
            assert!(link.raw_target().len() <= 512);
        }
        let want = expected_non_empty
            .get(name.as_str())
            .copied()
            .ok_or_else(|| io::Error::other(format!("unexpected wikilinks seed: {name}")))?;
        assert_eq!(
            !links.is_empty(),
            want,
            "wikilinks seed {name}: expected non_empty={want}, got {links:?}"
        );
        seen.insert(name);
    }
    assert_eq!(seen.len(), expected_non_empty.len());
    Ok(())
}

#[test]
fn replay_doc_validate_render_corpus() -> TestResult {
    let expected: BTreeMap<&str, bool> = BTreeMap::from([
        ("bookmarks.json", true),
        ("callout-details.json", true),
        ("drawing-mermaid.json", true),
        ("nested-table.json", true),
        ("nested-too-deep.json", false),
        ("task-list.json", true),
        ("text-too-long.json", false),
        ("unsafe-link.json", false),
    ]);
    let mut seen = BTreeSet::new();
    for (name, data) in load_corpus("doc_validate_render")? {
        fuzzing::doc_validate_render(&data);
        let parsed = doc::parse_and_validate(&data);
        let want = expected
            .get(name.as_str())
            .copied()
            .ok_or_else(|| io::Error::other(format!("unexpected doc_validate_render seed: {name}")))?;
        assert_eq!(
            parsed.is_ok(),
            want,
            "doc_validate_render seed {name}: expected valid={want}, got {parsed:?}"
        );
        if let Ok(valid_doc) = parsed {
            let html = doc::render_html(&valid_doc)?;
            assert!(!html.is_empty(), "valid seed {name} must render non-empty HTML");
        }
        seen.insert(name);
    }
    assert_eq!(seen.len(), expected.len());
    Ok(())
}

#[test]
fn replay_doc_roundtrip_corpus() -> TestResult {
    let mut saw_lossy_unsupported = false;
    let mut rendered_valid = 0usize;
    for (name, data) in load_corpus("doc_roundtrip")? {
        fuzzing::doc_roundtrip(&data);
        let input = std::str::from_utf8(&data)?;
        let converted = if name.ends_with(".md") {
            doc::from_markdown(input)
        } else {
            doc::from_html(input)
        };
        if name == "unsupported.html" {
            saw_lossy_unsupported = true;
            assert!(
                !converted.lossless,
                "unsupported.html must report lossy conversion"
            );
        }
        if matches!(
            name.as_str(),
            "lexical.html" | "markdown.md" | "tables.html" | "tinymce.html"
        ) {
            let html = doc::render_html(&converted.doc)?;
            assert!(
                !html.is_empty(),
                "valid roundtrip seed {name} must render non-empty HTML"
            );
            rendered_valid += 1;
        }
    }
    assert!(saw_lossy_unsupported, "missing unsupported.html lossy control");
    assert_eq!(rendered_valid, 4, "all four positive roundtrip seeds must render");
    Ok(())
}

#[test]
fn replay_github_membership_corpus() -> TestResult {
    use oxshelf_core::access::github_org::Membership;

    for (name, data) in load_corpus("github_membership")? {
        let expected = match name.as_str() {
            "active.json" => Membership::Active,
            "pending.json" => Membership::Pending,
            _ => Membership::Unverified,
        };
        assert_eq!(fuzzing::github_membership(&data), expected, "{name}");
    }
    Ok(())
}

#[test]
fn replay_github_emails_corpus() -> TestResult {
    for (name, data) in load_corpus("github_emails")? {
        assert_eq!(fuzzing::github_emails(&data), name == "primary.json", "{name}");
    }
    Ok(())
}

#[test]
fn replay_sign_in_code_corpus() -> TestResult {
    for (name, data) in load_corpus("sign_in_code")? {
        assert_eq!(fuzzing::sign_in_code(&data), name == "authenticated", "{name}");
    }
    Ok(())
}

#[test]
fn replay_mirror_front_matter_corpus() -> TestResult {
    for (_name, data) in load_corpus("mirror_front_matter")? {
        fuzzing::mirror_front_matter(&data);
    }
    Ok(())
}

#[test]
fn replay_mirror_document_corpus() -> TestResult {
    for (_name, data) in load_corpus("mirror_document")? {
        fuzzing::mirror_document(&data);
    }
    Ok(())
}

#[test]
fn replay_wiki_purifier_batches_corpus() -> TestResult {
    for (_name, data) in load_corpus("wiki_purifier_batches")? {
        fuzzing::wiki_purifier_batches(&data);
    }
    Ok(())
}
