//! Shared BookStack portable ZIP wire types and content references.

mod models;
mod references;

pub use models::*;
pub use references::*;

/// Whether a string is truthy under PHP's string-to-bool conversion.
///
/// ```
/// use oxshelf_core::exports::php_truthy;
/// assert!(!php_truthy("0"));
/// assert!(php_truthy(" 0"));
/// ```
pub fn php_truthy(s: &str) -> bool {
    !s.is_empty() && s != "0"
}
