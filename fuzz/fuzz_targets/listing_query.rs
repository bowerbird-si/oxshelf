//! Fuzzes REST API `ListingQuery` (`count`, `offset`, `sort`, `filter[field:op]`) parsing
//! and allowlisted SQL `QueryBuilder` generation (T13).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::{
    config::OxShelfConfig,
    listing::{ListingQuery, ListingSpec},
};
use sqlx::{MySql, QueryBuilder};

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

fuzz_target!(|data: &[u8]| {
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

    let mut qb = QueryBuilder::<MySql>::new("SELECT e.id FROM entities e WHERE 1=1");
    listing.push_filters(&mut qb);
    listing.push_page(&mut qb);
    let sql = qb.sql();
    let sql = sql.as_str();
    assert!(sql.starts_with("SELECT e.id FROM entities e WHERE 1=1"));
    assert!(sql.contains(" ORDER BY e."));
    assert!(sql.ends_with(" LIMIT ? OFFSET ?"));

    if let Ok(text) = std::str::from_utf8(data) {
        let raw_pairs: Vec<(&str, &str)> = text.split('&').filter_map(|pair| pair.split_once('=')).collect();
        let raw_listing = ListingQuery::parse(&config, &SPEC, raw_pairs);
        assert!((1..=100).contains(&raw_listing.count));
    }
});
