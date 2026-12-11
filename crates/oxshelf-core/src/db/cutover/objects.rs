//! Required objects derived from the same pinned DDL used for installation.

use std::collections::{BTreeMap, BTreeSet};

use super::{DbConn, DbKind, Error, Result, Sql, TablePrefix, schema};

#[derive(PartialEq, Eq)]
struct KeyColumn {
    name: String,
    collation: Option<String>,
    prefixed: bool,
}

#[derive(Default)]
struct Objects {
    names: BTreeSet<String>,
    types: BTreeSet<String>,
    unique: BTreeMap<(String, String), Vec<KeyColumn>>,
    primary: BTreeSet<(String, String)>,
    foreign_keys: BTreeSet<String>,
}

impl Objects {
    fn from_schema(kind: DbKind, prefix: &TablePrefix, database_collation: Option<&str>) -> Result<Self> {
        let mut objects = Self::default();
        let mut collations = BTreeMap::new();
        let mut table_collations = BTreeMap::new();
        for ddl in schema::cutover_ddl(kind, prefix) {
            let mut table = "";
            for line in ddl.lines().map(str::trim) {
                if let Some(fields) = create_fields(line, "CREATE TABLE ") {
                    table = identifier(fields[0]);
                    let name = relation_name(kind, table);
                    objects.names.insert(name.clone());
                    objects.types.insert(name);
                } else if let Some(fields) = create_fields(line, "CREATE UNIQUE INDEX ")
                    .or_else(|| create_fields(line, "CREATE INDEX "))
                {
                    let name = relation_name(kind, identifier(fields[0]));
                    if line.starts_with("CREATE UNIQUE ") {
                        objects.unique.insert(
                            (relation_name(kind, identifier(fields[2])), key_name(kind, &name)),
                            key_columns(kind, fields[3..].join(" ").as_str())?,
                        );
                    }
                    objects.names.insert(name);
                } else if let Some(fields) =
                    create_fields(line, "CREATE SEQUENCE ").or_else(|| create_fields(line, "CREATE VIEW "))
                {
                    let name = relation_name(kind, identifier(fields[0]));
                    objects.names.insert(name.clone());
                    objects.types.insert(name);
                } else if !line.starts_with("--") {
                    let mut fields = line.split_whitespace();
                    let column = fields.next().unwrap_or("");
                    let column_type = fields.next();
                    if kind == DbKind::Sqlite
                        && matches!(column_type, Some("TEXT" | "INTEGER" | "REAL" | "BLOB"))
                        && let Some(collation) = collation_clause(line)
                    {
                        collations.insert(
                            (relation_name(kind, table), normalize_key(column)),
                            Some(collation),
                        );
                    }
                    if kind == DbKind::Postgres && column_type.is_some_and(postgres_collatable_type) {
                        let collation =
                            postgres_collation_clause(line).unwrap_or_else(|| "default".to_owned());
                        collations.insert(
                            (relation_name(kind, table), normalize_key(column)),
                            Some(format!("pg_catalog\0{collation}")),
                        );
                    }
                    if kind.mysql_family()
                        && let Some(fields) = create_fields(line, "CONSTRAINT ")
                        && fields[1..].starts_with(&["FOREIGN", "KEY"])
                    {
                        objects
                            .foreign_keys
                            .insert(identifier(fields[0]).to_ascii_lowercase());
                    }
                    if database_collation.is_some() {
                        if let Some((_, collation)) = line.split_once(" COLLATE=") {
                            table_collations
                                .insert(table.to_owned(), collation.trim_end_matches(';').to_owned());
                        }
                        // BookStack puts one column on each line. The additive DDL also
                        // groups columns separated by comma-space, unlike its type arguments.
                        for definition in line.split(", ") {
                            let mut fields = definition.split_whitespace();
                            let name = fields.next().unwrap_or("");
                            if fields.next().is_some_and(mysql_collatable_type) {
                                collations.insert(
                                    (table.to_owned(), normalize_key(name)),
                                    collation_clause(definition),
                                );
                            }
                        }
                    }
                    if kind == DbKind::Postgres && line.contains(" AS IDENTITY") {
                        let column = line.split_whitespace().next().unwrap_or("");
                        let seq = format!("{table}_{}_seq", identifier(column));
                        objects.names.insert(seq.clone());
                        objects.types.insert(seq);
                    }
                    if let Some((before, after)) = line.split_once("PRIMARY KEY") {
                        let name = match kind {
                            DbKind::Postgres => format!("{table}_pkey"),
                            _ => "PRIMARY".to_owned(),
                        };
                        if kind == DbKind::Postgres {
                            objects.names.insert(name.clone());
                        }
                        let cols = if before.is_empty() {
                            key_columns(kind, after)?
                        } else {
                            vec![key_column(kind, column)]
                        };
                        let key = (relation_name(kind, table), key_name(kind, &name));
                        objects.primary.insert(key.clone());
                        objects.unique.insert(key, cols);
                    } else if let Some(rest) = line.strip_prefix("UNIQUE KEY ") {
                        let (key, columns) = rest
                            .split_once(' ')
                            .ok_or_else(|| Error::table("invalid unique key in pinned schema", table))?;
                        objects.unique.insert(
                            (table.to_owned(), key_name(kind, identifier(key))),
                            key_columns(kind, columns)?,
                        );
                    }
                }
            }
        }
        for ((table, _), columns) in &mut objects.unique {
            for column in columns {
                let collation = collations.get(&(table.clone(), column.name.clone()));
                if kind == DbKind::Sqlite {
                    column.collation.get_or_insert_with(|| {
                        collation
                            .cloned()
                            .flatten()
                            .unwrap_or_else(|| "BINARY".to_owned())
                    });
                } else if kind == DbKind::Postgres {
                    let expected = collation
                        .or_else(|| {
                            column
                                .name
                                .strip_prefix("lower")
                                .and_then(|inner| collations.get(&(table.clone(), inner.to_owned())))
                        })
                        .cloned()
                        .flatten();
                    if let Some(explicit) = column.collation.take() {
                        column.collation = Some(format!("pg_catalog\0{explicit}"));
                    } else {
                        column.collation = expected;
                    }
                } else if let (Some(database_collation), Some(collation)) = (database_collation, collation) {
                    // The OxShelf migration ledger inherits the database default.
                    column.collation = Some(collation.clone().unwrap_or_else(|| {
                        table_collations
                            .get(table)
                            .map(String::as_str)
                            .unwrap_or(database_collation)
                            .to_ascii_uppercase()
                    }));
                }
            }
        }
        Ok(objects)
    }
}

fn mysql_collatable_type(ty: &str) -> bool {
    matches!(
        ty.split(['(', ','])
            .next()
            .unwrap_or("")
            .to_ascii_uppercase()
            .as_str(),
        "CHAR" | "VARCHAR" | "TINYTEXT" | "TEXT" | "MEDIUMTEXT" | "LONGTEXT" | "ENUM" | "SET"
    )
}

fn postgres_collatable_type(ty: &str) -> bool {
    matches!(
        ty.split(['(', ','])
            .next()
            .unwrap_or("")
            .to_ascii_uppercase()
            .as_str(),
        "CHAR" | "CHARACTER" | "VARCHAR" | "TEXT"
    )
}

// This is the layout of our checked-in DDL, not a parser for arbitrary SQL.
fn create_fields<'a>(line: &'a str, command: &str) -> Option<Vec<&'a str>> {
    let rest = line.strip_prefix(command)?;
    Some(
        rest.strip_prefix("IF NOT EXISTS ")
            .unwrap_or(rest)
            .split_whitespace()
            .collect(),
    )
}

fn identifier(value: &str) -> &str {
    value.trim_matches(['"', '`'])
}

fn relation_name(kind: DbKind, name: &str) -> String {
    match kind {
        // Prefixes and template identifiers are ASCII. Explicit relation names
        // truncate at 63 bytes. Implicit identity/PK names fit with any valid prefix.
        DbKind::Postgres => name[..name.len().min(63)].to_owned(),
        DbKind::Sqlite => name.to_ascii_lowercase(),
        _ => name.to_owned(),
    }
}

fn key_name(kind: DbKind, name: &str) -> String {
    match kind {
        DbKind::Sqlite if name == "PRIMARY" => "PRIMARY".to_owned(),
        DbKind::Sqlite | DbKind::Postgres => relation_name(kind, name),
        DbKind::MySql | DbKind::MariaDb => name.to_owned(),
    }
}

fn key_columns(kind: DbKind, list: &str) -> Result<Vec<KeyColumn>> {
    let list = list
        .trim()
        .trim_end_matches([',', ';'])
        .strip_prefix('(')
        .and_then(|list| list.strip_suffix(')'))
        .ok_or_else(|| Error::new("invalid key column list in pinned schema"))?;
    Ok(list.split(',').map(|item| key_column(kind, item)).collect())
}

fn collation_clause(sql: &str) -> Option<String> {
    let (_, rest) = sql.split_once(" COLLATE ")?;
    Some(identifier(rest.split_whitespace().next()?.trim_end_matches([',', ';'])).to_ascii_uppercase())
}

fn postgres_collation_clause(sql: &str) -> Option<String> {
    let (_, rest) = sql.split_once(" COLLATE ")?;
    Some(identifier(rest.split_whitespace().next()?.trim_end_matches([',', ';'])).to_owned())
}

fn key_column(kind: DbKind, key: &str) -> KeyColumn {
    KeyColumn {
        name: normalize_key(key.split_once(" COLLATE ").map_or(key, |(column, _)| column)),
        collation: if kind == DbKind::Postgres {
            postgres_collation_clause(key)
        } else {
            collation_clause(key)
        },
        prefixed: false,
    }
}

fn normalize_key(key: &str) -> String {
    key.replace("::text", "")
        .replace(['"', '`', '(', ')', ' '], "")
        .to_ascii_lowercase()
}

pub(super) async fn reject_collisions(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    reject_collisions_inner(db, prefix, true)
        .await
        .map_err(Into::into)
}

pub(crate) async fn reject_schema_collisions(
    db: &mut DbConn,
    prefix: &TablePrefix,
) -> std::result::Result<(), schema::MigrationError> {
    reject_collisions_inner(db, prefix, false)
        .await
        .map_err(Into::into)
}

enum CheckError {
    Sql(sqlx::Error),
    Incompatible(String),
}

impl From<sqlx::Error> for CheckError {
    fn from(err: sqlx::Error) -> Self {
        Self::Sql(err)
    }
}

impl From<Error> for CheckError {
    fn from(err: Error) -> Self {
        Self::Incompatible(err.to_string())
    }
}

impl From<CheckError> for Error {
    fn from(err: CheckError) -> Self {
        match err {
            CheckError::Sql(sql) => sql.into(),
            CheckError::Incompatible(message) => Error::new(message),
        }
    }
}

impl From<CheckError> for schema::MigrationError {
    fn from(err: CheckError) -> Self {
        match err {
            CheckError::Sql(sql) => sql.into(),
            CheckError::Incompatible(_) => Self::Incompatible,
        }
    }
}

async fn reject_collisions_inner(
    db: &mut DbConn,
    prefix: &TablePrefix,
    include_cutover_marker: bool,
) -> std::result::Result<(), CheckError> {
    let kind = db.kind();
    let objects = Objects::from_schema(kind, prefix, None)?;
    if kind == DbKind::Postgres {
        // Triggers are table-local. Standalone types without a pg_class entry
        // (typrelid = 0, such as enums and domains) conflict with planned tables,
        // views, and sequences during creation (PostgreSQL checks pg_type for all
        // three even though sequences skip creating a row type), not with indexes
        // or primary keys.
        let mut relations = objects.names;
        let mut types = objects.types;
        if include_cutover_marker {
            let marker = relation_name(kind, &format!("{}{}", prefix.as_str(), super::MARKER));
            relations.insert(marker.clone());
            types.insert(marker);
        }
        let query = "
            SELECT 'rel', c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname=current_schema()

            UNION ALL
            SELECT 'type', t.typname::text FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
            WHERE n.nspname=current_schema() AND t.typrelid=0";
        for row in db.fetch_all(Sql::new(query)).await? {
            let namespace = row.text(0)?;
            let name = row.text(1)?;
            let collides = if namespace == "type" {
                types.contains(name)
            } else {
                relations.contains(name)
            };
            if collides {
                return Err(CheckError::Incompatible(format!(
                    "target namespace is not empty; required schema object {name} already exists"
                )));
            }
        }
        return Ok(());
    }
    let query = match kind {
        // SQLite triggers have their own namespace, independent of relations.
        DbKind::Sqlite => "SELECT name FROM main.sqlite_schema WHERE type IN ('table', 'view', 'index')",
        DbKind::MySql | DbKind::MariaDb => {
            // MySQL 8 and MariaDB 10.6 scope foreign key names to the database.
            // Unlike table-local index names, they can collide on unrelated tables.
            "SELECT CONSTRAINT_NAME FROM information_schema.table_constraints
             WHERE CONSTRAINT_SCHEMA=DATABASE() AND CONSTRAINT_TYPE='FOREIGN KEY'"
        }
        DbKind::Postgres => unreachable!(),
    };
    let required = if kind.mysql_family() {
        objects.foreign_keys
    } else {
        let mut names = objects.names;
        if include_cutover_marker {
            names.insert(relation_name(
                kind,
                &format!("{}{}", prefix.as_str(), super::MARKER),
            ));
        }
        names
    };
    for row in db.fetch_all(Sql::new(query)).await? {
        let name = row.text(0)?.to_ascii_lowercase();
        if required.contains(&name) {
            return Err(CheckError::Incompatible(format!(
                "target namespace is not empty; required schema object {name} already exists"
            )));
        }
    }
    Ok(())
}

// Compare the target catalog with installation DDL before hashing rows.
// In particular, raw and pre-graph imports legitimately have no additive rows.
pub(super) async fn verify_required_columns(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    verify_required_columns_excluding(db, prefix, &[]).await
}

pub(super) async fn verify_required_columns_excluding(
    db: &mut DbConn,
    prefix: &TablePrefix,
    excluded_tables: &[&str],
) -> Result<()> {
    let mut required = BTreeMap::<String, BTreeSet<String>>::new();
    for ddl in schema::cutover_ddl(db.kind(), prefix) {
        let mut table = None;
        for line in ddl.lines().map(str::trim) {
            if let Some(fields) = create_fields(line, "CREATE TABLE ") {
                table = Some(identifier(fields[0]));
            } else if let Some(fields) = create_fields(line, "ALTER TABLE ")
                && fields.get(1..3) == Some(&["ADD", "COLUMN"])
            {
                required
                    .entry(identifier(fields[0]).to_owned())
                    .or_default()
                    .insert(identifier(fields[3]).to_owned());
            } else if line.starts_with(')') {
                table = None;
            } else if let Some(table) = table {
                // MySQL's additive DDL can declare several columns on one line.
                for field in line.split(", ") {
                    let mut tokens = field.split_whitespace();
                    let (Some(name), Some(ty)) = (tokens.next(), tokens.next()) else {
                        continue;
                    };
                    if matches!(
                        ty.split(['(', ','])
                            .next()
                            .unwrap_or("")
                            .to_ascii_lowercase()
                            .as_str(),
                        "varchar"
                            | "char"
                            | "text"
                            | "mediumtext"
                            | "longtext"
                            | "int"
                            | "integer"
                            | "bigint"
                            | "smallint"
                            | "tinyint"
                            | "date"
                            | "timestamp"
                            | "timestamptz"
                            | "json"
                            | "jsonb"
                            | "boolean"
                            | "blob"
                            | "mediumblob"
                            | "bytea"
                            | "double"
                            | "real"
                    ) {
                        required
                            .entry(table.to_owned())
                            .or_default()
                            .insert(identifier(name).to_owned());
                    }
                }
            }
        }
    }
    for (physical, required) in required {
        let table = physical
            .strip_prefix(prefix.as_str())
            .ok_or_else(|| Error::new("invalid table prefix in installation DDL"))?;
        if excluded_tables.contains(&table) {
            continue;
        }
        let columns = super::rows::columns(db, prefix, table).await?;
        for name in required {
            if !columns.iter().any(|column| column.name == name) {
                return Err(Error::table(
                    "missing verification column",
                    &format!("{table}.{name}"),
                ));
            }
        }
    }
    Ok(())
}

pub(super) async fn verify_unique_keys(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    verify_unique_keys_inner(db, prefix).await.map_err(Into::into)
}

pub(crate) async fn verify_schema_unique_keys(
    db: &mut DbConn,
    prefix: &TablePrefix,
) -> std::result::Result<(), schema::MigrationError> {
    verify_unique_keys_inner(db, prefix).await.map_err(Into::into)
}

async fn verify_unique_keys_inner(
    db: &mut DbConn,
    prefix: &TablePrefix,
) -> std::result::Result<(), CheckError> {
    let kind = db.kind();
    // Return one row per key column in key order. Exclude partial or invalid
    // indexes since they cannot enforce the DDL's full-table uniqueness.
    let index_keys = match kind {
        DbKind::Postgres => {
            "
            SELECT t.relname::text, i.relname::text, pg_get_indexdef(i.oid,k.ordinal,false),
                   COALESCE(cn.nspname::text, ''), COALESCE(c.collname::text, ''),
                   CASE WHEN x.indisprimary THEN 1 ELSE 0 END
            FROM pg_index x JOIN pg_class i ON i.oid=x.indexrelid
                JOIN pg_class t ON t.oid=x.indrelid JOIN pg_namespace n ON n.oid=t.relnamespace
                CROSS JOIN LATERAL generate_series(1,x.indnkeyatts) k(ordinal)
                LEFT JOIN pg_collation c ON c.oid=x.indcollation[k.ordinal - 1]
                LEFT JOIN pg_namespace cn ON cn.oid=c.collnamespace
            WHERE n.nspname=current_schema() AND x.indisunique AND x.indisvalid
                AND x.indislive AND x.indisready AND x.indpred IS NULL
            ORDER BY t.relname,i.relname,k.ordinal"
        }
        DbKind::Sqlite => {
            "
            SELECT t.name,CASE WHEN i.origin='pk' THEN 'PRIMARY' ELSE i.name END,c.name,c.coll,c.seqno,CASE WHEN i.origin='pk' THEN 1 ELSE 0 END FROM main.sqlite_schema t
                JOIN pragma_index_list(t.name,'main') i
                JOIN pragma_index_xinfo(i.name,'main') c
            WHERE t.type='table' AND i.[unique]=1 AND i.partial=0 AND c.[key]=1
            UNION ALL
            SELECT t.name,'PRIMARY',c.name,'BINARY',c.pk,1 FROM main.sqlite_schema t
                JOIN pragma_table_info(t.name,'main') c
            WHERE t.type='table' AND c.pk>0
                AND NOT EXISTS (SELECT 1 FROM pragma_index_list(t.name,'main') i WHERE i.origin='pk')
            ORDER BY 1,2,5"
        }
        DbKind::MySql | DbKind::MariaDb => {
            "
            SELECT s.TABLE_NAME,s.INDEX_NAME,s.COLUMN_NAME,IF(s.SUB_PART IS NULL,0,1),COALESCE(c.COLLATION_NAME,''),IF(s.INDEX_NAME='PRIMARY',1,0)
            FROM information_schema.statistics s LEFT JOIN information_schema.columns c
                ON c.TABLE_SCHEMA=s.TABLE_SCHEMA AND c.TABLE_NAME=s.TABLE_NAME AND c.COLUMN_NAME=s.COLUMN_NAME
            WHERE s.TABLE_SCHEMA=DATABASE() AND s.NON_UNIQUE=0
            ORDER BY s.TABLE_NAME,s.INDEX_NAME,s.SEQ_IN_INDEX"
        }
    };
    let mut actual = BTreeMap::<_, Vec<_>>::new();
    let mut primary = BTreeSet::new();
    for row in db.fetch_all(Sql::new(index_keys)).await? {
        let key = (relation_name(kind, row.text(0)?), key_name(kind, row.text(1)?));
        if row.integer(5)? != 0 {
            primary.insert(key.clone());
        }
        actual.entry(key).or_default().push(KeyColumn {
            name: normalize_key(row.text(2).unwrap_or("")),
            collation: match kind {
                DbKind::Sqlite => row.text(3).ok().map(str::to_ascii_uppercase),
                DbKind::MySql | DbKind::MariaDb => {
                    let name = row.text(4)?;
                    (!name.is_empty()).then(|| name.to_ascii_uppercase())
                }
                DbKind::Postgres => {
                    let ns = row.text(3)?;
                    let name = row.text(4)?;
                    (!name.is_empty()).then(|| format!("{ns}\0{name}"))
                }
            },
            prefixed: kind.mysql_family() && row.integer(3)? != 0,
        });
    }
    let database_collation = if kind.mysql_family() {
        db.fetch_optional(Sql::new(
            "SELECT DEFAULT_COLLATION_NAME FROM information_schema.schemata WHERE SCHEMA_NAME=DATABASE()",
        ))
        .await?
    } else {
        None
    };
    let database_collation = database_collation.as_ref().map(|row| row.text(0)).transpose()?;
    let expected = Objects::from_schema(kind, prefix, database_collation)?;
    for (name, columns) in expected.unique {
        if actual.get(&name) != Some(&columns) || expected.primary.contains(&name) != primary.contains(&name)
        {
            let (table, key) = name;
            return Err(CheckError::Incompatible(format!(
                "target is missing required unique key {key} on {table}, or its definition differs"
            )));
        }
    }
    Ok(())
}
