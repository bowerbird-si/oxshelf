//! Typed database primitives for OxShelf's v2 storage paths.
//!
//! ```no_run
//! # async fn example() -> sqlx::Result<()> {
//! use oxshelf_core::db::{DbKind, DbPool, Sql};
//! let pool = DbPool::connect(DbKind::Sqlite, "sqlite://wiki.db?mode=rwc", 4).await?;
//! let mut conn = pool.acquire().await?;
//! assert_eq!(conn.fetch_optional(Sql::new("SELECT 1")).await?.map(|row| row.integer(0)).transpose()?, Some(1));
//! # Ok(())
//! # }
//! ```

pub mod cutover;
mod pool;
mod portable;
mod query;
mod slice;

pub(crate) use pool::postgres_lock;
pub use pool::{DbBackend, DbConn, DbPool, DbTx};
pub use portable::{
    Bind, Changes, Column, Connection, DbQuery, Decode, Execute, QueryBuilder, query, query_scalar,
};
pub(crate) use portable::{FromDbRow, query_as, row_projection};
pub use query::{DbRow, DbValue, Sql};
pub use slice::{JobLease, PageContent};

/// Database dialect, including the MySQL-family collation distinction.
///
/// ```
/// use oxshelf_core::db::DbKind;
/// assert_eq!(DbKind::from_driver("pgsql"), Some(DbKind::Postgres));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DbKind {
    /// MySQL 8+, with the no-pad 0900 binary collation.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::db::DbKind::MySql.exact_collation(), "utf8mb4_0900_bin");
    /// ```
    MySql,
    /// MariaDB 10.6+, with its own no-pad binary collation.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::db::DbKind::MariaDb.exact_collation(), "utf8mb4_nopad_bin");
    /// ```
    MariaDb,
    /// PostgreSQL, without requiring extensions.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::db::DbKind::Postgres.exact_collation(), "\"C\"");
    /// ```
    Postgres,
    /// SQLite, configured for WAL on file-backed databases.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::db::DbKind::Sqlite.exact_collation(), "BINARY");
    /// ```
    Sqlite,
}

impl DbKind {
    /// Parses a BookStack-compatible `DB_CONNECTION` driver name.
    ///
    /// ```
    /// use oxshelf_core::db::DbKind;
    /// assert_eq!(DbKind::from_driver("postgresql"), Some(DbKind::Postgres));
    /// ```
    pub fn from_driver(driver: &str) -> Option<Self> {
        match driver {
            "mysql" => Some(Self::MySql),
            "mariadb" => Some(Self::MariaDb),
            "pgsql" | "postgres" | "postgresql" => Some(Self::Postgres),
            "sqlite" => Some(Self::Sqlite),
            _ => None,
        }
    }

    /// Returns trusted SQL collation syntax for exact-byte identity comparisons.
    /// Do not apply it to human-facing slugs, titles, or search terms.
    ///
    /// ```
    /// use oxshelf_core::db::DbKind;
    /// assert_eq!(format!("client_id COLLATE {}", DbKind::Sqlite.exact_collation()), "client_id COLLATE BINARY");
    /// ```
    pub const fn exact_collation(self) -> &'static str {
        match self {
            Self::MySql => "utf8mb4_0900_bin",
            Self::MariaDb => "utf8mb4_nopad_bin",
            Self::Postgres => "\"C\"",
            Self::Sqlite => "BINARY",
        }
    }

    // Runtime predicates also work with raw MySqlPool handles, whose server
    // family is not known. MySQL's PAD SPACE collations cannot implement this.
    pub(crate) fn exact_text(self, expression: &str) -> String {
        if self.mysql_family() {
            format!("CAST({expression} AS BINARY)")
        } else {
            format!("{expression} COLLATE {}", self.exact_collation())
        }
    }

    pub(crate) const fn desc(self) -> &'static str {
        match self {
            Self::Postgres => " DESC NULLS LAST",
            _ => " DESC",
        }
    }

    pub(crate) const fn asc(self) -> &'static str {
        match self {
            Self::Postgres => " ASC NULLS FIRST",
            _ => " ASC",
        }
    }

    pub(crate) fn contains_text(
        self,
        query: &mut QueryBuilder,
        column: &str,
        needle: &str,
        sqlite_ignore_case: bool,
    ) {
        // Keep MySQL's native column collation. SQLite INSTR is case-sensitive
        // regardless of the column's collation.
        match self {
            Self::MySql | Self::MariaDb => {
                query
                    .push(format!("INSTR({column},"))
                    .push_bind(needle)
                    .push(")>0");
            }
            Self::Postgres => {
                query
                    .push(format!("STRPOS(LOWER({column}),LOWER("))
                    .push_bind(needle)
                    .push("))>0");
            }
            Self::Sqlite if sqlite_ignore_case => {
                query
                    .push(format!("INSTR(LOWER({column}),LOWER("))
                    .push_bind(needle)
                    .push("))>0");
            }
            Self::Sqlite => {
                query
                    .push(format!("INSTR({column},"))
                    .push_bind(needle)
                    .push(")>0");
            }
        }
    }

    pub(crate) fn slug_matches(self, query: &mut QueryBuilder, column: &str, slug: &str) {
        if self == Self::Postgres {
            query
                .push(format!("LOWER({column})=LOWER("))
                .push_bind(slug)
                .push(")");
        } else {
            query.push(format!("{column}=")).push_bind(slug);
        }
    }

    pub(crate) const fn mysql_family(self) -> bool {
        matches!(self, Self::MySql | Self::MariaDb)
    }
}

pub(crate) fn serialize_legacy_timestamp<S: serde::Serializer>(
    value: &Option<time::OffsetDateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::Serialize as _;
    let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let formatted = value
        .map(|timestamp| timestamp.format(format))
        .transpose()
        .map_err(serde::ser::Error::custom)?;
    formatted.serialize(serializer)
}
