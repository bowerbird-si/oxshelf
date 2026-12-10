use sqlx::{AssertSqlSafe, Row, SqlSafeStr};

use super::{DbConn, DbKind, pool::Session};

/// One typed SQL bind. Use the native SQLx handles for driver-specific types.
///
/// ```
/// use oxshelf_core::db::{DbValue, Sql};
/// let _ = Sql::new("SELECT ?").bind(DbValue::Integer(42));
/// ```
#[derive(Clone, Copy, Debug)]
pub enum DbValue<'a> {
    /// Signed 64-bit integer.
    ///
    /// ```
    /// let _ = oxshelf_core::db::DbValue::Integer(42);
    /// ```
    Integer(i64),
    /// UTF-8 text with no trimming or normalization.
    ///
    /// ```
    /// let _ = oxshelf_core::db::DbValue::Text("token ");
    /// ```
    Text(&'a str),
    /// Raw bytes.
    ///
    /// ```
    /// let _ = oxshelf_core::db::DbValue::Bytes(b"raw");
    /// ```
    Bytes(&'a [u8]),
    /// Boolean.
    ///
    /// ```
    /// let _ = oxshelf_core::db::DbValue::Bool(true);
    /// ```
    Bool(bool),
    /// A nullable text parameter.
    ///
    /// ```
    /// let _ = oxshelf_core::db::DbValue::OptionalText(None);
    /// ```
    OptionalText(Option<&'a str>),
    /// A timestamp with an offset, using the native timestamp type where available.
    ///
    /// ```
    /// let _ = oxshelf_core::db::DbValue::Timestamp(time::OffsetDateTime::UNIX_EPOCH);
    /// ```
    Timestamp(time::OffsetDateTime),
    /// Native JSON/JSONB on server databases and encoded JSON text on SQLite.
    ///
    /// ```
    /// let value = serde_json::json!({"key": "value"});
    /// let _ = oxshelf_core::db::DbValue::Json(&value);
    /// ```
    Json(&'a serde_json::Value),
}

impl From<i64> for DbValue<'_> {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl<'a> From<&'a str> for DbValue<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value)
    }
}

/// A trusted SQL template and its ordered bind parameters.
///
/// Use `?` for binds, and `??` for a literal PostgreSQL question-mark operator.
/// PostgreSQL templates use standard-conforming strings (use `E'…'` for
/// backslash escapes). Do not mix `?` placeholders with native `$1` binds.
///
/// ```
/// use oxshelf_core::db::{DbKind, Sql};
/// assert_eq!(Sql::new("SELECT ?, '?'").bind("value").render(DbKind::Postgres), "SELECT $1, '?'");
/// ```
#[must_use]
pub struct Sql<'a> {
    template: sqlx::SqlStr,
    values: Vec<DbValue<'a>>,
}

impl<'a> Sql<'a> {
    /// Starts a query. Dynamic SQL needs SQLx's explicit `AssertSqlSafe`.
    ///
    /// ```
    /// let _ = oxshelf_core::db::Sql::new("SELECT 1");
    /// ```
    pub fn new(template: impl SqlSafeStr) -> Self {
        Self {
            template: template.into_sql_str(),
            values: Vec::new(),
        }
    }

    /// Appends a bind parameter without interpolating its contents.
    ///
    /// ```
    /// let _ = oxshelf_core::db::Sql::new("SELECT ?, ?").bind("a string").bind(5_i64);
    /// ```
    pub fn bind(mut self, value: impl Into<DbValue<'a>>) -> Self {
        self.values.push(value.into());
        self
    }

    /// Renders the template for the given dialect without inlining any data.
    ///
    /// ```
    /// use oxshelf_core::db::{DbKind, Sql};
    /// assert_eq!(Sql::new("SELECT ? -- ?").render(DbKind::Postgres), "SELECT $1 -- ?");
    /// ```
    pub fn render(&self, kind: DbKind) -> String {
        if kind == DbKind::Postgres {
            postgres_placeholders(self.template.as_str())
        } else {
            self.template.as_str().to_owned()
        }
    }
}

/// Native row wrapper. Match the variant to decode database-specific types.
///
/// ```
/// # fn example(row: &oxshelf_core::db::DbRow) -> sqlx::Result<()> {
/// let id = row.integer(0)?;
/// # Ok(())
/// # }
/// ```
pub enum DbRow {
    /// A row from either MySQL or MariaDB.
    ///
    /// ```
    /// # fn example(row: sqlx::mysql::MySqlRow) {
    /// let _ = oxshelf_core::db::DbRow::MySql(row);
    /// # }
    /// ```
    MySql(sqlx::mysql::MySqlRow),
    /// A PostgreSQL row.
    ///
    /// ```
    /// # fn example(row: sqlx::postgres::PgRow) {
    /// let _ = oxshelf_core::db::DbRow::Postgres(row);
    /// # }
    /// ```
    Postgres(sqlx::postgres::PgRow),
    /// A SQLite row.
    ///
    /// ```
    /// # fn example(row: sqlx::sqlite::SqliteRow) {
    /// let _ = oxshelf_core::db::DbRow::Sqlite(row);
    /// # }
    /// ```
    Sqlite(sqlx::sqlite::SqliteRow),
}

impl DbRow {
    /// Decodes a non-null integer by zero-based column index.
    /// MySQL unsigned values outside the signed 64-bit range return an error.
    ///
    /// ```
    /// # fn example(row: &oxshelf_core::db::DbRow) -> sqlx::Result<i64> {
    /// row.integer(0)
    /// # }
    /// ```
    pub fn integer(&self, index: usize) -> sqlx::Result<i64> {
        match self {
            Self::MySql(row) => row.try_get(index).or_else(|_| {
                i64::try_from(row.try_get::<u64, _>(index)?)
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))
            }),
            Self::Postgres(row) => row
                .try_get(index)
                .or_else(|_| row.try_get::<i32, _>(index).map(i64::from))
                .or_else(|_| row.try_get::<i16, _>(index).map(i64::from)),
            Self::Sqlite(row) => row.try_get(index),
        }
    }

    /// Decodes a non-null text column by zero-based index.
    ///
    /// ```
    /// # fn example(row: &oxshelf_core::db::DbRow) -> sqlx::Result<&str> {
    /// row.text(0)
    /// # }
    /// ```
    pub fn text(&self, index: usize) -> sqlx::Result<&str> {
        match self {
            Self::MySql(row) => row.try_get(index),
            Self::Postgres(row) => row.try_get(index),
            Self::Sqlite(row) => row.try_get(index),
        }
    }
    /// Decodes a nullable timestamp by zero-based index.
    ///
    /// ```
    /// # fn example(row: &oxshelf_core::db::DbRow) -> sqlx::Result<Option<time::OffsetDateTime>> {
    /// row.timestamp(0)
    /// # }
    /// ```
    pub fn timestamp(&self, index: usize) -> sqlx::Result<Option<time::OffsetDateTime>> {
        match self {
            Self::MySql(row) => row.try_get(index),
            Self::Postgres(row) => row.try_get(index),
            Self::Sqlite(row) => row.try_get(index),
        }
    }
}

macro_rules! query {
    ($sql:ident, $kind:ident, $db:ident, $method:ident) => {{
        let mut query = sqlx::query(AssertSqlSafe($sql.render($kind)));
        for value in $sql.values {
            query = match value {
                DbValue::Integer(value) => query.bind(value),
                DbValue::Text(value) => query.bind(value),
                DbValue::Bytes(value) => query.bind(value),
                DbValue::Bool(value) => query.bind(value),
                DbValue::Timestamp(value) if $kind == DbKind::Sqlite => {
                    query.bind(super::portable::sqlite_timestamp(value)?)
                }
                DbValue::Timestamp(value) => query.bind(value.to_offset(time::UtcOffset::UTC)),
                DbValue::OptionalText(value) => query.bind(value),
                DbValue::Json(value) => query.bind(sqlx::types::Json(value)),
            };
        }
        query.$method(&mut **$db).await
    }};
}

macro_rules! executor {
    ($handle:ident) => {
        impl $handle {
            /// Executes a parameterized statement and returns the affected row count.
            ///
            /// ```no_run
            /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
            /// use oxshelf_core::db::Sql;
            /// let mut conn = pool.acquire().await?;
            /// conn.execute(Sql::new("DELETE FROM jobs WHERE id=?").bind(42_i64)).await?;
            /// let mut tx = pool.begin_write().await?;
            /// tx.execute(Sql::new("DELETE FROM jobs WHERE id=?").bind(42_i64)).await?;
            /// tx.commit().await
            /// # }
            /// ```
            pub async fn execute(&mut self, sql: Sql<'_>) -> sqlx::Result<u64> {
                let kind = self.kind();
                match &mut self.session {
                    Session::MySql(db) => query!(sql, kind, db, execute).map(|r| r.rows_affected()),
                    Session::Postgres(db) => query!(sql, kind, db, execute).map(|r| r.rows_affected()),
                    Session::Sqlite(db) => query!(sql, kind, db, execute).map(|r| r.rows_affected()),
                }
            }

            /// Reads the first matching row, or `None` if no row matches.
            ///
            /// ```no_run
            /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
            /// use oxshelf_core::db::Sql;
            /// let mut conn = pool.acquire().await?;
            /// let _ = conn.fetch_optional(Sql::new("SELECT 1")).await?;
            /// let mut tx = pool.begin_write().await?;
            /// let _ = tx.fetch_optional(Sql::new("SELECT 1")).await?;
            /// tx.commit().await
            /// # }
            /// ```
            pub async fn fetch_optional(&mut self, sql: Sql<'_>) -> sqlx::Result<Option<DbRow>> {
                let kind = self.kind();
                match &mut self.session {
                    Session::MySql(db) => query!(sql, kind, db, fetch_optional).map(|r| r.map(DbRow::MySql)),
                    Session::Postgres(db) => {
                        query!(sql, kind, db, fetch_optional).map(|r| r.map(DbRow::Postgres))
                    }
                    Session::Sqlite(db) => {
                        query!(sql, kind, db, fetch_optional).map(|r| r.map(DbRow::Sqlite))
                    }
                }
            }

            /// Collects all matching rows from a bounded result set.
            ///
            /// ```no_run
            /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
            /// use oxshelf_core::db::Sql;
            /// let mut conn = pool.acquire().await?;
            /// assert_eq!(conn.fetch_all(Sql::new("SELECT 1")).await?.len(), 1);
            /// let mut tx = pool.begin_write().await?;
            /// assert_eq!(tx.fetch_all(Sql::new("SELECT 1")).await?.len(), 1);
            /// tx.commit().await
            /// # }
            /// ```
            pub async fn fetch_all(&mut self, sql: Sql<'_>) -> sqlx::Result<Vec<DbRow>> {
                let kind = self.kind();
                match &mut self.session {
                    Session::MySql(db) => {
                        query!(sql, kind, db, fetch_all).map(|r| r.into_iter().map(DbRow::MySql).collect())
                    }
                    Session::Postgres(db) => {
                        query!(sql, kind, db, fetch_all).map(|r| r.into_iter().map(DbRow::Postgres).collect())
                    }
                    Session::Sqlite(db) => {
                        query!(sql, kind, db, fetch_all).map(|r| r.into_iter().map(DbRow::Sqlite).collect())
                    }
                }
            }
        }
    };
}

executor!(DbConn);

pub(super) fn postgres_placeholders(sql: &str) -> String {
    use std::fmt::Write as _;

    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut start = 0;
    let mut param = 0;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            quote @ (b'\'' | b'"') => {
                let escaped = quote == b'\''
                    && matches!(prev, Some(b'e' | b'E'))
                    && (i < 2 || !identifier_byte(bytes[i - 2]));
                i = quoted_end(bytes, i, quote, escaped);
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(bytes, i),
            b'$' if !prev.is_some_and(identifier_byte) => {
                let rest = &sql[i + 1..];
                let end = rest.bytes().take_while(|b| tag_byte(*b)).count();
                if rest.as_bytes().get(end) == Some(&b'$')
                    && !rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
                {
                    let tag_end = i + end + 2;
                    let tag = &sql[i..tag_end];
                    i = sql[tag_end..]
                        .find(tag)
                        .map_or(sql.len(), |pos| tag_end + pos + tag.len());
                } else {
                    i += 1;
                }
            }
            b'?' => {
                out.push_str(&sql[start..i]);
                i += 1;
                if bytes.get(i) == Some(&b'?') {
                    out.push('?');
                    i += 1;
                } else {
                    param += 1;
                    // Formatting into a String cannot fail.
                    let _ = write!(out, "${param}");
                }
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push_str(&sql[start..]);
    out
}

fn tag_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

fn identifier_byte(byte: u8) -> bool {
    tag_byte(byte) || byte == b'$'
}

fn quoted_end(bytes: &[u8], mut i: usize, quote: u8, escaped: bool) -> usize {
    i += 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) != Some(&quote) {
                return i + 1;
            }
            i += 2;
        } else if escaped && bytes[i] == b'\\' {
            i += 2;
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn block_comment_end(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    let mut depth = 1;
    while let Some(pair) = bytes.get(i..i + 2) {
        match pair {
            b"/*" => {
                depth += 1;
                i += 2;
            }
            b"*/" => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rewrites_live_postgres_binds() {
        let query = Sql::new(
            r#"SELECT ?, 'x''?', "c""?", E'\'?', $$?$$, $test$?$test$, $é$?$é$, doc ?? ?, doc ??| array['x'] /* ? /* ? */ ? */ -- ?
        WHERE x = ?"#,
        );
        assert_eq!(
            query.render(DbKind::Postgres),
            r#"SELECT $1, 'x''?', "c""?", E'\'?', $$?$$, $test$?$test$, $é$?$é$, doc ? $2, doc ?| array['x'] /* ? /* ? */ ? */ -- ?
        WHERE x = $3"#
        );
        assert_eq!(query.render(DbKind::Sqlite), query.template.as_ref());
    }
}
