use std::collections::BTreeMap;

use futures_util::{Stream, TryStreamExt};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Row};
use time::{Date, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use super::{Error, Result, sql};
use crate::db::{DbConn, DbKind, DbRow, DbValue, Sql, pool::Session};
use crate::schema::TablePrefix;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Type {
    Integer,
    Float,
    Bool,
    Text,
    Bytes,
    Timestamp,
    Date,
    Json,
}

#[derive(Clone)]
pub(super) struct Column {
    pub(super) name: String,
    ty: Type,
    identity: bool,
}

impl Column {
    fn quoted(&self, kind: DbKind) -> String {
        TablePrefix::default().quoted_table(kind, &self.name)
    }

    fn projection(&self, kind: DbKind) -> String {
        let q = self.quoted(kind);
        match (self.ty, kind) {
            (Type::Integer | Type::Json, DbKind::MySql | DbKind::MariaDb) => {
                format!("CAST({q} AS CHAR CHARACTER SET utf8mb4)")
            }
            (Type::Integer | Type::Json, _) => format!("CAST({q} AS TEXT)"),
            (Type::Bool, _) => format!("CAST(CAST({q} AS INTEGER) AS TEXT)"),
            _ => q,
        }
    }
}

pub(super) async fn columns(db: &mut DbConn, prefix: &TablePrefix, table: &str) -> Result<Vec<Column>> {
    let name = format!("{}{table}", prefix.as_str());
    let kind = db.kind();
    let query = match kind {
        DbKind::MySql | DbKind::MariaDb => Sql::new(
            "SELECT column_name,data_type,'' FROM information_schema.columns
             WHERE table_schema=DATABASE() AND table_name=? ORDER BY column_name",
        ),
        DbKind::Postgres => Sql::new(
            "SELECT column_name::text,data_type::text,
             CASE WHEN is_identity='YES' OR column_default LIKE 'nextval(%' THEN 'sequence' ELSE '' END
             FROM information_schema.columns WHERE table_schema=current_schema() AND table_name=?
             ORDER BY column_name",
        ),
        DbKind::Sqlite => {
            Sql::new("SELECT name,lower(type),'' FROM pragma_table_info(?, 'main') ORDER BY name")
        }
    };
    let mut cols = db
        .fetch_all(query.bind(name.as_str()))
        .await?
        .iter()
        .map(|row| {
            let name = row.text(0)?;
            let physical = row.text(1)?;
            let ty = match physical {
                "bigint" | "integer" | "int" | "smallint" | "tinyint" | "mediumint" => Type::Integer,
                "double" | "double precision" | "real" | "float" => Type::Float,
                "boolean" => Type::Bool,
                "blob" | "longblob" | "mediumblob" | "tinyblob" | "bytea" | "binary" | "varbinary" => {
                    Type::Bytes
                }
                "timestamp" | "datetime" | "timestamp with time zone" => Type::Timestamp,
                "date" => Type::Date,
                "json" | "jsonb" => Type::Json,
                "text" | "mediumtext" | "longtext" | "varchar" | "character varying" | "char"
                | "character"
                    if (table.starts_with("mcp_") && matches!(name, "scopes" | "redirect_uris"))
                        || (table == "oxshelf_page_extensions" && name == "frontmatter") =>
                {
                    Type::Json
                }
                "text" if kind == DbKind::Sqlite && table == "api_tokens" && name == "expires_at" => {
                    Type::Date
                }
                "text" if kind == DbKind::Sqlite && name.ends_with("_at") => Type::Timestamp,
                "text" | "mediumtext" | "longtext" | "tinytext" | "varchar" | "character varying"
                | "char" | "character" => Type::Text,
                _ => return Err(Error::table("unsupported column type", table)),
            };
            Ok(Column {
                name: name.to_owned(),
                ty,
                identity: row.text(2)? == "sequence",
            })
        })
        .collect::<Result<Vec<_>>>()?;
    // Catalog sorting depends on database collation.
    cols.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    if cols.is_empty() {
        return Err(Error::table("missing or unreadable table", table));
    }
    Ok(cols)
}

enum Cell {
    Null,
    Integer(i128),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    Timestamp(OffsetDateTime),
    Date(Date),
    Json(serde_json::Value),
}

enum InvalidCell {
    Decode,
    Range,
}

macro_rules! nullable {
    ($row:expr, $index:expr, $ty:ty) => {
        match $row {
            DbRow::MySql(row) => row.try_get::<Option<$ty>, _>($index),
            DbRow::Postgres(row) => row.try_get::<Option<$ty>, _>($index),
            DbRow::Sqlite(row) => row.try_get::<Option<$ty>, _>($index),
        }
        .map_err(|_| InvalidCell::Decode)?
    };
}

impl Cell {
    fn read(row: &DbRow, index: usize, ty: Type) -> std::result::Result<Self, InvalidCell> {
        Ok(match ty {
            Type::Integer | Type::Bool => match nullable!(row, index, String) {
                Some(n) => Self::Integer(n.parse().map_err(|_| InvalidCell::Decode)?),
                None => Self::Null,
            },
            Type::Float => match nullable!(row, index, f64) {
                Some(v) if v.is_finite() => Self::Float(v),
                Some(_) => return Err(InvalidCell::Decode),
                None => Self::Null,
            },
            Type::Text => nullable!(row, index, String).map_or(Self::Null, Self::Text),
            Type::Bytes => nullable!(row, index, Vec<u8>).map_or(Self::Null, Self::Bytes),
            Type::Timestamp => nullable!(row, index, OffsetDateTime)
                .map_or(Self::Null, |v| Self::Timestamp(v.to_offset(UtcOffset::UTC))),
            Type::Date => nullable!(row, index, Date).map_or(Self::Null, Self::Date),
            Type::Json => match nullable!(row, index, String) {
                Some(v) => Self::Json(serde_json::from_str(&v).map_err(|_| InvalidCell::Decode)?),
                None => Self::Null,
            },
        })
    }

    fn hash(&self, hash: &mut Sha256) {
        fn frame(hash: &mut Sha256, tag: u8, data: &[u8]) {
            hash.update([tag]);
            hash.update((data.len() as u64).to_be_bytes());
            hash.update(data);
        }
        match self {
            Self::Null => frame(hash, 0, &[]),
            Self::Integer(v) => frame(hash, 1, &v.to_be_bytes()),
            Self::Float(v) => {
                let bits = if *v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() };
                frame(hash, 7, &bits.to_be_bytes());
            }
            Self::Text(v) => frame(hash, 2, v.as_bytes()),
            Self::Bytes(v) => frame(hash, 3, v),
            Self::Timestamp(v) => frame(hash, 4, &v.unix_timestamp_nanos().to_be_bytes()),
            Self::Date(v) => frame(hash, 5, &v.to_julian_day().to_be_bytes()),
            Self::Json(v) => frame(hash, 6, normalized_json(v).as_bytes()),
        }
    }
}

// Compare JSON numbers by value, not lexical formatting. JSONB can expand an
// exponent and MySQL can emit one. Do not round through f64 in either direction.
fn normalized_json(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::Array(values) => format!(
            "[{}]",
            values.iter().map(normalized_json).collect::<Vec<_>>().join(",")
        ),
        Value::Object(values) => {
            let sorted: BTreeMap<_, _> = values.iter().collect();
            let members = sorted
                .into_iter()
                .map(|(key, value)| format!("{}:{}", Value::String(key.clone()), normalized_json(value)))
                .collect::<Vec<_>>();
            format!("{{{}}}", members.join(","))
        }
        Value::Number(number) => normalize_number(&number.to_string()),
        value => value.to_string(),
    }
}

fn normalize_number(number: &str) -> String {
    let (sign, unsigned) = number.strip_prefix('-').map_or(("", number), |n| ("-", n));
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (integer, fractional) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{integer}{fractional}");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    let significant = digits.trim_end_matches('0');
    let exponent = exponent.parse::<i128>().ok().and_then(|exponent| {
        exponent
            .checked_sub(fractional.len() as i128)?
            .checked_add((digits.len() - significant.len()) as i128)
    });
    if let Some(exponent) = exponent {
        format!("{sign}{significant}e{exponent}")
    } else {
        // Exponents outside the server JSON types' representable range can
        // still exist in SQLite. Retain the exact input rather than rounding.
        number.to_owned()
    }
}

fn read(row: &DbRow, table: &str, cols: &[Column], ordinal: u64) -> Result<Vec<Cell>> {
    cols.iter()
        .enumerate()
        .map(|(index, column)| {
            Cell::read(row, index, column.ty).map_err(|e| cell_error(e, table, column, ordinal))
        })
        .collect()
}

fn cell_error(error: InvalidCell, table: &str, column: &Column, ordinal: u64) -> Error {
    let message = match error {
        InvalidCell::Decode => "invalid or incompatible typed value",
        InvalidCell::Range => "unsigned value exceeds i64::MAX",
    };
    Error::new(format!(
        "{message} in {table}.{} at scan row {ordinal}",
        column.name
    ))
}

fn scan<'a>(
    db: &'a mut DbConn,
    prefix: &TablePrefix,
    table: &str,
    cols: &[Column],
    filter: &str,
) -> std::pin::Pin<Box<dyn Stream<Item = sqlx::Result<DbRow>> + Send + 'a>> {
    let kind = db.kind();
    let name = prefix.quoted_table(kind, table);
    let select = cols
        .iter()
        .map(|c| c.projection(kind))
        .collect::<Vec<_>>()
        .join(",");
    let statement = AssertSqlSafe(format!("SELECT {select} FROM {name}{filter}"));
    match &mut db.session {
        Session::MySql(db) => Box::pin(sqlx::query(statement).fetch(&mut **db).map_ok(DbRow::MySql)),
        Session::Postgres(db) => Box::pin(sqlx::query(statement).fetch(&mut **db).map_ok(DbRow::Postgres)),
        Session::Sqlite(db) => Box::pin(sqlx::query(statement).fetch(&mut **db).map_ok(DbRow::Sqlite)),
    }
}

#[derive(PartialEq, Eq, serde::Serialize)]
pub(super) struct Fingerprint {
    rows: u64,
    sha256: String,
    // Cheap high-water diagnostics are taken in the very same scan as the digest,
    // including keyless tables and edits that leave IDs and timestamps unchanged.
    #[serde(skip)]
    maxima: BTreeMap<String, i128>,
}

pub(super) async fn fingerprint(
    db: &mut DbConn,
    prefix: &TablePrefix,
    table: &str,
    select: &[&str],
    filter: &str,
    semantic: bool,
) -> Result<Fingerprint> {
    let mut cols = columns(db, prefix, table).await?;
    if !select.is_empty() {
        cols.retain(|c| select.contains(&c.name.as_str()));
        if cols.len() != select.len() {
            return Err(Error::table("missing verification columns", table));
        }
    }
    let mut stream = scan(db, prefix, table, &cols, filter);
    let mut hashes = Vec::new();
    let mut rows = 0;
    let mut maxima = BTreeMap::new();
    while let Some(row) = stream
        .try_next()
        .await
        .map_err(|_| Error::table("cannot read", table))?
    {
        rows += 1;
        let cells = read(&row, table, &cols, rows)?;
        let mut hash = Sha256::new();
        for (c, mut cell) in cols.iter().zip(cells) {
            if !semantic {
                let max = match &cell {
                    Cell::Integer(v) if c.name == "id" || c.name.ends_with("_id") => Some(*v),
                    Cell::Timestamp(v) => Some(v.unix_timestamp_nanos()),
                    _ => None,
                };
                if let Some(max) = max {
                    let current = maxima.entry(c.name.clone()).or_insert(max);
                    *current = (*current).max(max);
                }
            } else if table == "search_terms"
                && c.name == "term"
                && let Cell::Text(term) = cell
            {
                cell = Cell::Text(term.to_lowercase());
            }
            cell.hash(&mut hash);
        }
        hashes.push(<[u8; 32]>::from(hash.finalize()));
    }
    hashes.sort_unstable();
    if semantic && table != "search_terms" {
        hashes.dedup();
        rows = hashes.len() as u64;
    }
    let mut digest = Sha256::new();
    digest.update(b"oxshelf-cutover-v1\0");
    digest.update(table.as_bytes());
    for col in &cols {
        digest.update([0]);
        digest.update(col.name.as_bytes());
    }
    digest.update(rows.to_be_bytes());
    for hash in hashes {
        digest.update(hash);
    }
    Ok(Fingerprint {
        rows,
        sha256: hex::encode(digest.finalize()),
        maxima,
    })
}

pub(super) struct Endpoints<'a> {
    pub(super) from: &'a TablePrefix,
    pub(super) to: &'a TablePrefix,
}

pub(super) async fn copy(
    source: &mut DbConn,
    target: &mut DbConn,
    prefixes: &Endpoints<'_>,
    table: &str,
    only: &[&str],
) -> Result<()> {
    let mut src = columns(source, prefixes.from, table).await?;
    let mut dst = columns(target, prefixes.to, table).await?;
    if !only.is_empty() {
        src.retain(|c| only.contains(&c.name.as_str()));
        dst.retain(|c| only.contains(&c.name.as_str()));
    }
    if dst.len() != src.len()
        || dst.iter().zip(&src).any(|(d, s)| {
            d.name != s.name
                || (d.ty != s.ty
                    && !matches!(
                        (d.ty, s.ty),
                        (Type::Bool, Type::Integer) | (Type::Integer, Type::Bool)
                    ))
        })
    {
        return Err(Error::table("incompatible source and target columns", table));
    }
    let kind = target.kind();
    let quoted = dst.iter().map(|c| c.quoted(kind)).collect::<Vec<_>>().join(",");
    let into = prefixes.to.quoted_table(kind, table);
    let mut stream = scan(source, prefixes.from, table, &src, "");
    let mut ordinal = 0;
    while let Some(row) = stream
        .try_next()
        .await
        .map_err(|_| Error::table("cannot read", table))?
    {
        ordinal += 1;
        let cells = read(&row, table, &src, ordinal)?;
        let mut placeholders = Vec::with_capacity(dst.len());
        let mut temporal = Vec::with_capacity(dst.len());
        for (column, cell) in dst.iter().zip(&cells) {
            let (placeholder, formatted) = match cell {
                Cell::Null => ("NULL", None),
                Cell::Timestamp(v) if kind != DbKind::Sqlite => {
                    // MySQL's typed bind uses UTC and preserves microseconds.
                    (
                        "?",
                        if kind == DbKind::Postgres {
                            Some(
                                v.format(&Rfc3339)
                                    .map_err(|_| Error::table("unrepresentable timestamp", table))?,
                            )
                        } else {
                            None
                        },
                    )
                }
                Cell::Date(v) => ("?", Some(v.to_string())),
                Cell::Float(v) => {
                    let placeholder = match kind {
                        DbKind::Postgres => "CAST(CAST(? AS TEXT) AS DOUBLE PRECISION)",
                        DbKind::MySql | DbKind::MariaDb => "CAST(? AS DOUBLE)",
                        DbKind::Sqlite => "CAST(? AS REAL)",
                    };
                    (placeholder, Some(v.to_string()))
                }
                Cell::Integer(v) if *v > i128::from(i64::MAX) => {
                    if !kind.mysql_family() {
                        return Err(cell_error(InvalidCell::Range, table, column, ordinal));
                    }
                    ("CAST(? AS UNSIGNED)", Some(v.to_string()))
                }
                _ => ("?", None),
            };
            let placeholder = match (cell, kind) {
                (Cell::Date(_), DbKind::Postgres) => "CAST(CAST(? AS TEXT) AS DATE)",
                (Cell::Timestamp(_), DbKind::Postgres) => "CAST(CAST(? AS TEXT) AS TIMESTAMPTZ)",
                _ => placeholder,
            };
            placeholders.push(placeholder);
            temporal.push(formatted);
        }
        let mut query = sql(format!(
            "INSERT INTO {into} ({quoted}) VALUES ({})",
            placeholders.join(",")
        ));
        for ((column, cell), formatted) in dst.iter().zip(&cells).zip(&temporal) {
            let bind = if let Some(text) = formatted {
                DbValue::Text(text)
            } else {
                match cell {
                    Cell::Null => continue,
                    Cell::Integer(v) if column.ty == Type::Bool && matches!(v, 0 | 1) => {
                        DbValue::Bool(*v == 1)
                    }
                    Cell::Integer(_) if column.ty == Type::Bool => {
                        return Err(cell_error(InvalidCell::Decode, table, column, ordinal));
                    }
                    Cell::Integer(v) => DbValue::Integer(
                        i64::try_from(*v)
                            .map_err(|_| cell_error(InvalidCell::Range, table, column, ordinal))?,
                    ),
                    Cell::Text(v) => DbValue::Text(v),
                    Cell::Bytes(v) => DbValue::Bytes(v),
                    Cell::Timestamp(v) => DbValue::Timestamp(*v),
                    Cell::Json(v) => DbValue::Json(v),
                    Cell::Date(_) | Cell::Float(_) => {
                        return Err(Error::table("unrepresentable scalar", table));
                    }
                }
            };
            query = query.bind(bind);
        }
        target.execute(query).await.map_err(|_| {
            Error::new(format!(
                "target rejected {table} scan row {ordinal}; check target schema constraints"
            ))
        })?;
    }
    Ok(())
}

pub(super) async fn reset_sequences(db: &mut DbConn, prefix: &TablePrefix, table: &str) -> Result<()> {
    if db.kind() != DbKind::Postgres {
        return Ok(());
    }
    let name = prefix.quoted_table(db.kind(), table);
    for column in columns(db, prefix, table)
        .await?
        .into_iter()
        .filter(|c| c.identity)
    {
        let q = column.quoted(db.kind());
        db.execute(sql(format!(
            "SELECT setval(pg_get_serial_sequence(?, ?), GREATEST(COALESCE(MAX({q}),1),1), COALESCE(MAX({q})>=1,FALSE)) FROM {name}"
        )).bind(name.as_str()).bind(column.name.as_str())).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(cell: &Cell) -> [u8; 32] {
        let mut digest = Sha256::new();
        cell.hash(&mut digest);
        digest.finalize().into()
    }

    #[test]
    fn typed_encoding_separates_null_blank_bytes_and_numbers() {
        let values = [
            Cell::Null,
            Cell::Text(String::new()),
            Cell::Bytes(vec![]),
            Cell::Text("17".into()),
            Cell::Bytes(b"17".to_vec()),
            Cell::Integer(17),
        ];
        let hashes: std::collections::BTreeSet<_> = values.iter().map(hash).collect();
        assert_eq!(hashes.len(), values.len());
        assert_ne!(hash(&Cell::Bytes(vec![0, 0xff])), hash(&Cell::Bytes(vec![0])));
    }

    #[test]
    fn numeric_and_key_order_equivalence_does_not_round_json() -> serde_json::Result<()> {
        let a = Cell::Json(serde_json::from_str(
            r#"{"x":[1.10,{"c":null,"b":-0.00}],"n":123456789012345678901234567890}"#,
        )?);
        let b = Cell::Json(serde_json::from_str(
            r#"{"n":1.2345678901234567890123456789e29,"x":[11e-1,{"b":0,"c":null}]}"#,
        )?);
        let c = Cell::Json(serde_json::from_str(
            r#"{"x":[1.10,{"c":null,"b":-0.00}],"n":123456789012345678901234567891}"#,
        )?);
        assert_eq!(hash(&a), hash(&b));
        assert_ne!(hash(&b), hash(&c));
        Ok(())
    }
}
