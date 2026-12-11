use std::sync::atomic::{AtomicU64, Ordering};

use oxshelf_core::schema::TablePrefix;

pub(super) type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn in_ci() -> bool {
    std::env::var("CI").is_ok_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub(super) fn test_url() -> Result<Option<String>> {
    let Some(url) = std::env::var_os("TEST_MYSQL_URL") else {
        if std::env::var_os("OXSHELF_REQUIRE_MYSQL_TESTS").as_deref() == Some("1".as_ref()) || in_ci() {
            return Err("TEST_MYSQL_URL is required in CI or when OXSHELF_REQUIRE_MYSQL_TESTS=1".into());
        }
        return Ok(None);
    };
    Ok(Some(
        url.into_string().map_err(|_| "TEST_MYSQL_URL is not UTF-8")?,
    ))
}

pub(super) fn unique_prefix() -> Result<TablePrefix> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // Fixed widths plus the trailing '_' keep namespaces disjoint. The sequence
    // separates threads, the PID separates live processes, and the nonce guards
    // against reusing a namespace after a process exits without cleaning up.
    let sequence = u32::try_from(NEXT.fetch_add(1, Ordering::Relaxed))?;
    let pid = std::process::id();
    let nonce = rand::random::<u32>();
    let prefix = format!("q{pid:08x}{sequence:08x}{nonce:08x}_");
    Ok(TablePrefix::new(&prefix)?)
}
