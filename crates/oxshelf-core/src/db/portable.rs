use std::{fmt::Display, future::Future};

use sqlx::{AssertSqlSafe, Row, SqlSafeStr, ValueRef, types::Json};
use time::OffsetDateTime;

use super::{DbConn, DbKind, DbPool, DbRow, pool::Session, query::postgres_placeholders};

#[derive(Clone)]
enum BindValue {
    Signed(Option<i64>),
    Unsigned(Option<u64>),
    Text(Option<String>),
    Bytes(Option<Vec<u8>>),
    Bool(Option<bool>),
    Timestamp(Option<OffsetDateTime>),
    Date(Option<time::Date>),
    DateTime(Option<time::PrimitiveDateTime>),
    Json(Option<serde_json::Value>),
    Float(Option<f64>),
}

mod sealed {
    pub(crate) trait Bind {
        fn append(value: Option<Self>, query: &mut super::Statement)
        where
            Self: Sized;
    }
}

/// A value that can be passed as a parameter to a portable query.
///
/// ```
/// use oxshelf_core::db::QueryBuilder;
/// let mut select = QueryBuilder::new("SELECT ");
/// select.push_bind(42_u64);
/// assert_eq!(select.sql(), "SELECT ?");
/// ```
#[allow(private_bounds)]
pub trait Bind: sealed::Bind {}

macro_rules! bind {
    ($ty:ty, $variant:ident, $convert:expr) => {
        impl sealed::Bind for $ty {
            fn append(value: Option<Self>, query: &mut Statement) {
                query.values.push(BindValue::$variant(value.map($convert)));
            }
        }
        impl Bind for $ty {}
    };
}

bind!(i8, Signed, i64::from);
bind!(i16, Signed, i64::from);
bind!(i32, Signed, i64::from);
bind!(i64, Signed, |v| v);
bind!(u8, Unsigned, u64::from);
bind!(u16, Unsigned, u64::from);
bind!(u32, Unsigned, u64::from);
bind!(u64, Unsigned, |v| v);
bind!(bool, Bool, |v| v);
bind!(f32, Float, f64::from);
bind!(f64, Float, |v| v);
bind!(String, Text, |v| v);
bind!(&str, Text, str::to_owned);
bind!(Vec<u8>, Bytes, |v| v);
bind!(&[u8], Bytes, <[u8]>::to_vec);
bind!(time::Date, Date, |v| v);
bind!(time::PrimitiveDateTime, DateTime, |v| v);
bind!(OffsetDateTime, Timestamp, |v: OffsetDateTime| v
    .to_offset(time::UtcOffset::UTC));

impl<T: Bind + Clone> sealed::Bind for &T {
    fn append(value: Option<Self>, query: &mut Statement) {
        T::append(value.cloned(), query);
    }
}
impl<T: Bind + Clone> Bind for &T {}

impl<T: Bind> sealed::Bind for Option<T> {
    fn append(value: Option<Self>, query: &mut Statement) {
        T::append(value.flatten(), query);
    }
}
impl<T: Bind> Bind for Option<T> {}

impl<T: serde::Serialize> sealed::Bind for Json<T> {
    fn append(value: Option<Self>, query: &mut Statement) {
        match value.map(|Json(v)| serde_json::to_value(v)).transpose() {
            Ok(v) => query.values.push(BindValue::Json(v)),
            Err(error) => query.error = Some(error.to_string()),
        }
    }
}
impl<T: serde::Serialize> Bind for Json<T> {}

#[derive(Clone)]
pub(crate) struct Statement {
    sql: String,
    values: Vec<BindValue>,
    error: Option<String>,
}

impl Statement {
    fn new(sql: String) -> Self {
        Self {
            sql,
            values: Vec::new(),
            error: None,
        }
    }

    fn bind(&mut self, value: impl Bind) {
        sealed::Bind::append(Some(value), self);
    }
}

/// A named or positional column in a portable row.
///
/// ```no_run
/// fn positional(index: impl oxshelf_core::db::Column) { let _ = index; }
/// ```
pub trait Column:
    Copy
    + Display
    + sqlx::ColumnIndex<sqlx::mysql::MySqlRow>
    + sqlx::ColumnIndex<sqlx::postgres::PgRow>
    + sqlx::ColumnIndex<sqlx::sqlite::SqliteRow>
{
}
impl Column for &str {}
impl Column for usize {}

/// A Rust type that can be decoded from a portable column.
///
/// ```no_run
/// fn decode(row: &oxshelf_core::db::DbRow) -> sqlx::Result<i64> { row.try_get(0) }
/// ```
pub trait Decode: Sized {
    /// Decodes a column, rejecting invalid or out-of-range values.
    ///
    /// ```
    /// # fn example(row: &oxshelf_core::db::DbRow) -> sqlx::Result<i64> {
    /// <i64 as oxshelf_core::db::Decode>::decode(row, 0_usize)
    /// # }
    /// ```
    fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self>;
}

macro_rules! native_decode {
    ($ty:ty) => {
        impl Decode for $ty {
            fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
                match row {
                    DbRow::MySql(row) => row.try_get(col),
                    DbRow::Postgres(row) => row.try_get(col),
                    DbRow::Sqlite(row) => row.try_get(col),
                }
            }
        }
    };
}

native_decode!(String);
native_decode!(Vec<u8>);
native_decode!(OffsetDateTime);
native_decode!(time::Date);

impl Decode for f64 {
    fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
        match row {
            DbRow::MySql(row) => row
                .try_get(col)
                .or_else(|_| row.try_get::<f32, _>(col).map(f64::from)),
            DbRow::Postgres(row) => row
                .try_get(col)
                .or_else(|_| row.try_get::<f32, _>(col).map(f64::from)),
            DbRow::Sqlite(row) => row.try_get(col),
        }
    }
}

impl Decode for f32 {
    fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
        Ok(f64::decode(row, col)? as Self)
    }
}

impl Decode for bool {
    fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
        match row {
            DbRow::MySql(row) => row.try_get(col),
            DbRow::Postgres(row) => row
                .try_get(col)
                .or_else(|_| pg_integer(row, col).map(|value| value != 0)),
            DbRow::Sqlite(row) => row.try_get(col),
        }
    }
}

fn pg_integer(row: &sqlx::postgres::PgRow, col: impl Column) -> sqlx::Result<i64> {
    row.try_get(col)
        .or_else(|_| row.try_get::<i32, _>(col).map(i64::from))
        .or_else(|_| row.try_get::<i16, _>(col).map(i64::from))
}

fn integer(row: &DbRow, col: impl Column) -> sqlx::Result<i128> {
    match row {
        DbRow::MySql(row) => row
            .try_get::<i64, _>(col)
            .map(i128::from)
            .or_else(|_| row.try_get::<u64, _>(col).map(i128::from)),
        DbRow::Postgres(row) => pg_integer(row, col)
            .map(i128::from)
            .or_else(|_| row.try_get::<bool, _>(col).map(i128::from)),
        DbRow::Sqlite(row) => row.try_get::<i64, _>(col).map(i128::from),
    }
}

macro_rules! integer_decode {
    ($($ty:ty),+) => {$(
        impl Decode for $ty {
            fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
                Self::try_from(integer(row, col)?).map_err(|error| sqlx::Error::ColumnDecode {
                    index: col.to_string(),
                    source: Box::new(error),
                })
            }
        }
    )+};
}

integer_decode!(i8, i16, i32, i64, u8, u16, u32, u64);

impl<T: Decode> Decode for Option<T> {
    fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
        let is_null = match row {
            DbRow::MySql(row) => row.try_get_raw(col)?.is_null(),
            DbRow::Postgres(row) => row.try_get_raw(col)?.is_null(),
            DbRow::Sqlite(row) => row.try_get_raw(col)?.is_null(),
        };
        if is_null {
            Ok(None)
        } else {
            T::decode(row, col).map(Some)
        }
    }
}

impl<T: serde::de::DeserializeOwned> Decode for Json<T> {
    fn decode(row: &DbRow, col: impl Column) -> sqlx::Result<Self> {
        match row {
            DbRow::MySql(row) => row.try_get(col),
            DbRow::Postgres(row) => row.try_get(col),
            DbRow::Sqlite(row) => row.try_get(col),
        }
    }
}

impl DbRow {
    /// Decodes a portable column by name or zero-based index.
    ///
    /// ```no_run
    /// # fn example(row: &oxshelf_core::db::DbRow) -> sqlx::Result<()> {
    /// let id: i64 = row.try_get("id")?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_get<T: Decode, I: Column>(&self, col: I) -> sqlx::Result<T> {
        T::decode(self, col)
    }
}

pub(crate) trait FromDbRow: Sized {
    fn from_row(row: &DbRow) -> sqlx::Result<Self>;
}

macro_rules! tuple_row {
    ($($ty:ident $idx:literal),+) => {
        impl<$($ty: Decode),+> FromDbRow for ($($ty,)+) {
            fn from_row(row: &DbRow) -> sqlx::Result<Self> {
                Ok(($(row.try_get::<$ty, _>($idx)?,)+))
            }
        }
    };
}
tuple_row!(A 0);
tuple_row!(A 0, B 1);
tuple_row!(A 0, B 1, C 2);
tuple_row!(A 0, B 1, C 2, D 3);
tuple_row!(A 0, B 1, C 2, D 3, E 4);
tuple_row!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_row!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_row!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

macro_rules! row_projection {
    ($name:ident { $($field:ident $(=> ($($rule:tt)*))?),* $(,)? }) => {
        impl $crate::db::FromDbRow for $name {
            fn from_row(row: &$crate::db::DbRow) -> sqlx::Result<Self> {
                Ok(Self { $($field: $crate::db::row_projection!(@get row $field $($($rule)*)?)),* })
            }
        }
    };
    (@get $row:ident $field:ident) => { $row.try_get(stringify!($field))? };
    (@get $row:ident $field:ident rename = $name:literal) => { $row.try_get($name)? };
    (@get $row:ident $field:ident flatten) => { $crate::db::FromDbRow::from_row($row)? };
    (@get $row:ident $field:ident skip) => { Default::default() };
    (@get $row:ident $field:ident json) => { $row.try_get::<sqlx::types::Json<_>, _>(stringify!($field))?.0 };
    (@get $row:ident $field:ident json(nullable)) => {
        $row.try_get::<Option<sqlx::types::Json<_>>, _>(stringify!($field))?.map(|v| v.0)
    };
    (@get $row:ident $field:ident try_from = $ty:ty) => {
        $crate::db::row_projection!(@convert $row stringify!($field), $ty)
    };
    (@get $row:ident $field:ident rename = $name:literal, try_from = $ty:ty) => {
        $crate::db::row_projection!(@convert $row $name, $ty)
    };
    (@convert $row:ident $name:expr, $ty:ty) => {
        $row.try_get::<$ty, _>($name)?.try_into().map_err(|_| sqlx::Error::ColumnDecode {
            index: $name.to_owned(),
            source: "invalid value".into(),
        })?
    };
}
pub(crate) use row_projection;

/// A trusted parameterized SQL query and its result projection.
///
/// ```no_run
/// let _ = oxshelf_core::db::query("SELECT 1");
/// ```
pub struct DbQuery<T> {
    statement: Statement,
    project: fn(DbRow) -> sqlx::Result<T>,
}

/// Starts a portable query returning rows.
///
/// ```no_run
/// let _ = oxshelf_core::db::query("SELECT 1");
/// ```
pub fn query(statement: impl SqlSafeStr) -> DbQuery<DbRow> {
    DbQuery {
        statement: Statement::new(statement.into_sql_str().as_str().to_owned()),
        project: Ok,
    }
}

pub(crate) fn query_as<T: FromDbRow>(statement: impl SqlSafeStr) -> DbQuery<T> {
    DbQuery {
        statement: Statement::new(statement.into_sql_str().as_str().to_owned()),
        project: |r| T::from_row(&r),
    }
}

/// Starts a portable query projecting the first column.
///
/// ```no_run
/// let _ = oxshelf_core::db::query_scalar::<i64>("SELECT 1");
/// ```
pub fn query_scalar<T: Decode>(statement: impl SqlSafeStr) -> DbQuery<T> {
    DbQuery {
        statement: Statement::new(statement.into_sql_str().as_str().to_owned()),
        project: |r| r.try_get(0),
    }
}

/// A pool or checked-out session that can execute portable queries.
///
/// ```no_run
/// fn executor(target: impl oxshelf_core::db::Execute) { let _ = target; }
/// ```
pub trait Execute {
    /// Borrows an existing session or checks out a session from a pool.
    ///
    /// ```no_run
    /// # async fn example(mut pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// use oxshelf_core::db::Execute;
    /// let connection = pool.connection().await?;
    /// # Ok(())
    /// # }
    /// ```
    fn connection(&mut self) -> impl Future<Output = sqlx::Result<Connection<'_>>> + Send;
}

/// A connection checked out from a pool or borrowed from a transaction.
///
/// ```no_run
/// fn kind(connection: &oxshelf_core::db::Connection<'_>) -> oxshelf_core::db::DbKind { connection.kind() }
/// ```
pub enum Connection<'a> {
    /// A session checked out for one operation.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let _ = oxshelf_core::db::Connection::Pooled(pool.acquire().await?);
    /// # Ok(())
    /// # }
    /// ```
    Pooled(DbConn),
    /// A session borrowed for one operation.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let mut tx = pool.begin_write().await?;
    /// let _ = oxshelf_core::db::Connection::Borrowed(&mut tx);
    /// # Ok(())
    /// # }
    /// ```
    Borrowed(&'a mut DbConn),
}

impl std::ops::Deref for Connection<'_> {
    type Target = DbConn;
    fn deref(&self) -> &DbConn {
        match self {
            Self::Pooled(db) => db,
            Self::Borrowed(db) => db,
        }
    }
}

impl std::ops::DerefMut for Connection<'_> {
    fn deref_mut(&mut self) -> &mut DbConn {
        match self {
            Self::Pooled(db) => db,
            Self::Borrowed(db) => db,
        }
    }
}

impl Execute for &DbPool {
    async fn connection(&mut self) -> sqlx::Result<Connection<'_>> {
        (*self).acquire().await.map(Connection::Pooled)
    }
}

impl Execute for &mut DbConn {
    async fn connection(&mut self) -> sqlx::Result<Connection<'_>> {
        Ok(Connection::Borrowed(self))
    }
}

impl Execute for &mut super::DbTx {
    async fn connection(&mut self) -> sqlx::Result<Connection<'_>> {
        Ok(Connection::Borrowed(self))
    }
}

fn unsigned(value: Option<u64>) -> sqlx::Result<Option<i64>> {
    value
        .map(i64::try_from)
        .transpose()
        .map_err(|error| sqlx::Error::Encode(Box::new(error)))
}

macro_rules! unsigned_bind {
    (mysql, $value:expr) => {
        $value
    };
    ($driver:ident, $value:expr) => {
        unsigned($value)?
    };
}

pub(super) fn sqlite_timestamp(value: OffsetDateTime) -> sqlx::Result<String> {
    let value = value.to_offset(time::UtcOffset::UTC);
    let seconds = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let mut formatted = value
        .format(seconds)
        .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    let micros = value.microsecond();
    if micros != 0 {
        formatted.push_str(&format!(".{micros:06}"));
    }
    Ok(formatted)
}

macro_rules! timestamp_bind {
    (sqlite, $value:expr) => {
        $value.map(sqlite_timestamp).transpose()?
    };
    ($driver:ident, $value:expr) => {
        $value
    };
}

macro_rules! run {
    ($db:ident, $sql:ident, $values:ident, $number:ident, $method:ident) => {{
        let mut query = sqlx::query(AssertSqlSafe($sql));
        for value in $values {
            query = match value {
                BindValue::Signed(v) => query.bind(v),
                BindValue::Unsigned(v) => query.bind(unsigned_bind!($number, v)),
                BindValue::Text(v) => query.bind(v),
                BindValue::Bytes(v) => query.bind(v),
                BindValue::Bool(v) => query.bind(v),
                BindValue::Float(v) => query.bind(v),
                BindValue::Timestamp(v) => query.bind(timestamp_bind!($number, v)),
                BindValue::Date(v) => query.bind(v),
                BindValue::DateTime(v) => query.bind(v),
                BindValue::Json(v) => query.bind(v.map(Json)),
            };
        }
        query.$method(&mut **$db).await
    }};
}

/// The number of rows affected by a portable write.
///
/// ```no_run
/// fn affected(changes: &oxshelf_core::db::Changes) -> u64 { changes.rows_affected() }
/// ```
pub struct Changes(u64);

impl Changes {
    /// Returns the affected row count.
    ///
    /// ```no_run
    /// # fn example(result: &oxshelf_core::db::Changes) {
    /// let count = result.rows_affected();
    /// # }
    /// ```
    pub fn rows_affected(&self) -> u64 {
        self.0
    }
}

// Keep driver-specific futures out of the enclosing application future.
// Repository stacks can contain many serial or alternative query paths.
impl<T: Send> DbQuery<T> {
    /// Appends a bound parameter.
    ///
    /// ```no_run
    /// let _ = oxshelf_core::db::query("SELECT ?").bind(1_i64);
    /// ```
    pub fn bind(mut self, value: impl Bind) -> Self {
        self.statement.bind(value);
        self
    }

    fn render(self, kind: DbKind) -> sqlx::Result<(String, Vec<BindValue>)> {
        let Statement { sql, values, error } = self.statement;
        if let Some(error) = error {
            return Err(sqlx::Error::Encode(error.into()));
        }
        // SQLite write transactions already hold the writer reservation from BEGIN IMMEDIATE.
        let sql = match kind {
            DbKind::Postgres => postgres_placeholders(&sql),
            DbKind::Sqlite => {
                let mut sql = sql;
                for locking in [" FOR UPDATE SKIP LOCKED", " FOR UPDATE"] {
                    if sql.ends_with(locking) {
                        sql.truncate(sql.len() - locking.len());
                        break;
                    }
                }
                sql
            }
            _ => mysql_identifiers(&sql),
        };
        Ok((sql, values))
    }

    /// Executes a write and returns the affected row count.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let _ = oxshelf_core::db::query("DELETE FROM jobs WHERE id=?").bind(1_i64).execute(pool).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn execute(self, target: impl Execute + Send) -> impl Future<Output = sqlx::Result<Changes>> + Send {
        Box::pin(async move {
            let mut target = target;
            let mut target = target.connection().await?;
            let (sql, values) = self.render(target.kind())?;
            let count = match &mut target.session {
                Session::MySql(db) => run!(db, sql, values, mysql, execute)?.rows_affected(),
                Session::Postgres(db) => run!(db, sql, values, signed, execute)?.rows_affected(),
                Session::Sqlite(db) => run!(db, sql, values, sqlite, execute)?.rows_affected(),
            };
            Ok(Changes(count))
        })
    }

    pub(crate) fn insert_id(
        self,
        target: impl Execute + Send,
    ) -> impl Future<Output = sqlx::Result<u64>> + Send {
        Box::pin(async move {
            let mut self_query = self;
            let mut target = target;
            let mut target = target.connection().await?;
            if !target.kind().mysql_family() {
                self_query.statement.sql.push_str(" RETURNING id");
            }
            let (sql, values) = self_query.render(target.kind())?;
            match &mut target.session {
                Session::MySql(db) => Ok(run!(db, sql, values, mysql, execute)?.last_insert_id()),
                Session::Postgres(db) => {
                    DbRow::Postgres(run!(db, sql, values, signed, fetch_one)?).try_get(0)
                }
                Session::Sqlite(db) => DbRow::Sqlite(run!(db, sql, values, sqlite, fetch_one)?).try_get(0),
            }
        })
    }

    /// Reads the first row if one matches.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let _ = oxshelf_core::db::query("SELECT 1").fetch_optional(pool).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn fetch_optional(
        self,
        target: impl Execute + Send,
    ) -> impl Future<Output = sqlx::Result<Option<T>>> + Send {
        Box::pin(async move {
            let mut target = target;
            let mut target = target.connection().await?;
            let project = self.project;
            let (sql, values) = self.render(target.kind())?;
            let row = match &mut target.session {
                Session::MySql(db) => run!(db, sql, values, mysql, fetch_optional)?.map(DbRow::MySql),
                Session::Postgres(db) => run!(db, sql, values, signed, fetch_optional)?.map(DbRow::Postgres),
                Session::Sqlite(db) => run!(db, sql, values, sqlite, fetch_optional)?.map(DbRow::Sqlite),
            };
            row.map(project).transpose()
        })
    }

    /// Reads the first row or returns RowNotFound.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let _ = oxshelf_core::db::query("SELECT 1").fetch_one(pool).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_one(self, target: impl Execute + Send) -> sqlx::Result<T> {
        self.fetch_optional(target).await?.ok_or(sqlx::Error::RowNotFound)
    }

    /// Reads all matching rows.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let _ = oxshelf_core::db::query("SELECT 1").fetch_all(pool).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn fetch_all(self, target: impl Execute + Send) -> impl Future<Output = sqlx::Result<Vec<T>>> + Send {
        Box::pin(async move {
            let mut target = target;
            let mut target = target.connection().await?;
            let project = self.project;
            let (sql, values) = self.render(target.kind())?;
            match &mut target.session {
                Session::MySql(db) => run!(db, sql, values, mysql, fetch_all)?
                    .into_iter()
                    .map(DbRow::MySql)
                    .map(project)
                    .collect(),
                Session::Postgres(db) => run!(db, sql, values, signed, fetch_all)?
                    .into_iter()
                    .map(DbRow::Postgres)
                    .map(project)
                    .collect(),
                Session::Sqlite(db) => run!(db, sql, values, sqlite, fetch_all)?
                    .into_iter()
                    .map(DbRow::Sqlite)
                    .map(project)
                    .collect(),
            }
        })
    }
}

/// Builds portable SQL using trusted fragments and ordered parameters.
///
/// ```
/// use oxshelf_core::db::QueryBuilder;
/// let mut select = QueryBuilder::new("SELECT id FROM widgets WHERE name=");
/// select.push_bind("not SQL");
/// assert_eq!(select.sql(), "SELECT id FROM widgets WHERE name=?");
/// ```
pub struct QueryBuilder(Statement);

impl QueryBuilder {
    /// Begins a query with trusted SQL.
    ///
    /// ```
    /// let select = oxshelf_core::db::QueryBuilder::new("SELECT 1");
    /// ```
    pub fn new(sql: impl Into<String>) -> Self {
        Self(Statement::new(sql.into()))
    }

    /// Appends a fragment that the caller has verified is trusted SQL.
    ///
    /// ```
    /// let mut select = oxshelf_core::db::QueryBuilder::new("SELECT 1");
    /// select.push(" WHERE TRUE");
    /// ```
    pub fn push(&mut self, sql: impl Display) -> &mut Self {
        use std::fmt::Write as _;
        let _ = write!(self.0.sql, "{sql}");
        self
    }

    /// Appends a placeholder and records its bound value.
    ///
    /// ```
    /// let mut select = oxshelf_core::db::QueryBuilder::new("SELECT ");
    /// select.push_bind(10_i32);
    /// ```
    pub fn push_bind(&mut self, value: impl Bind) -> &mut Self {
        self.0.sql.push('?');
        self.0.bind(value);
        self
    }

    /// Borrows the SQL template, without substituting values.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::db::QueryBuilder::new("SELECT 1").sql(), "SELECT 1");
    /// ```
    pub fn sql(&self) -> &str {
        &self.0.sql
    }

    pub(crate) fn separated<'a>(&'a mut self, sep: &'a str) -> Separated<'a> {
        Separated {
            builder: self,
            sep,
            first: true,
        }
    }

    pub(crate) fn push_values<I: IntoIterator>(
        &mut self,
        values: I,
        mut row: impl FnMut(Separated<'_>, I::Item),
    ) -> &mut Self {
        self.push("VALUES ");
        let mut rows = self.separated(",");
        for value in values {
            rows.push("(");
            row(rows.builder.separated(","), value);
            rows.push_unseparated(")");
        }
        self
    }

    pub(crate) fn build(&mut self) -> DbQuery<DbRow> {
        DbQuery {
            statement: self.0.clone(),
            project: Ok,
        }
    }

    pub(crate) fn build_query_as<T: FromDbRow>(&mut self) -> DbQuery<T> {
        DbQuery {
            statement: self.0.clone(),
            project: |r| T::from_row(&r),
        }
    }

    /// Builds a query projecting its first column, retaining this builder for reuse.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let mut builder = oxshelf_core::db::QueryBuilder::new("SELECT 1");
    /// assert_eq!(builder.build_query_scalar::<i64>().fetch_one(pool).await?, 1);
    /// # Ok(())
    /// # }
    /// ```
    pub fn build_query_scalar<T: Decode>(&mut self) -> DbQuery<T> {
        DbQuery {
            statement: self.0.clone(),
            project: |r| r.try_get(0),
        }
    }
}

pub(crate) struct Separated<'a> {
    builder: &'a mut QueryBuilder,
    sep: &'a str,
    first: bool,
}

impl Separated<'_> {
    fn separator(&mut self) {
        if !self.first {
            self.builder.push(self.sep);
        }
        self.first = false;
    }

    pub(crate) fn push(&mut self, v: impl Display) -> &mut Self {
        self.separator();
        self.builder.push(v);
        self
    }

    pub(crate) fn push_unseparated(&mut self, v: impl Display) -> &mut Self {
        self.builder.push(v);
        self
    }

    pub(crate) fn push_bind(&mut self, v: impl Bind) -> &mut Self {
        self.separator();
        self.builder.push_bind(v);
        self
    }

    pub(crate) fn push_bind_unseparated(&mut self, v: impl Bind) -> &mut Self {
        self.builder.push_bind(v);
        self
    }
}

// Shared statements use standard double-quoted column identifiers. The legacy
// MySQL/MariaDB settings do not enable ANSI_QUOTES.
fn mysql_identifiers(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '`' => {
                out.push(c);
                while let Some(next) = chars.next() {
                    out.push(next);
                    if next == '\\' && c == '\'' {
                        out.extend(chars.next());
                    } else if next == c {
                        if chars.peek() == Some(&c) {
                            out.extend(chars.next());
                        } else {
                            break;
                        }
                    }
                }
            }
            '"' => {
                out.push('`');
                while let Some(next) = chars.next() {
                    match next {
                        '"' if chars.peek() == Some(&'"') => {
                            chars.next();
                            out.push('"');
                        }
                        '"' => {
                            out.push('`');
                            break;
                        }
                        '`' => out.push_str("``"),
                        _ => out.push(next),
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_identifier_rendering_keeps_quoted_data_intact() {
        assert_eq!(
            mysql_identifiers(r#"SELECT "order", "has`tick", 'a"b', `already_quoted`"#),
            r#"SELECT `order`, `has``tick`, 'a"b', `already_quoted`"#,
        );
    }

    #[tokio::test]
    async fn unsigned_bind_rejects_overflow() -> sqlx::Result<()> {
        let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
        assert!(matches!(
            query_scalar::<u64>("SELECT ?")
                .bind(u64::MAX)
                .fetch_one(&pool)
                .await,
            Err(sqlx::Error::Encode(_))
        ));
        assert_eq!(
            query_scalar::<u64>("SELECT ?")
                .bind(i64::MAX as u64)
                .fetch_one(&pool)
                .await?,
            i64::MAX as u64
        );
        Ok(())
    }
}
