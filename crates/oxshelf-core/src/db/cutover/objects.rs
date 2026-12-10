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
    unique: BTreeMap<(String, String), Vec<KeyColumn>>,
    foreign_keys: BTreeSet<String>,
}

impl Objects {
    fn from_schema(kind: DbKind, prefix: &TablePrefix) -> Result<Self> {
        let mut objects = Self::default();
        let mut collations = BTreeMap::new();
        for ddl in schema::cutover_ddl(kind, prefix) {
            let mut table = "";
            for line in ddl.lines().map(str::trim) {
                if let Some(fields) = create_fields(line, "CREATE TABLE ") {
                    table = identifier(fields[0]);
                    objects.names.insert(relation_name(kind, table));
                } else if let Some(fields) = create_fields(line, "CREATE UNIQUE INDEX ")
                    .or_else(|| create_fields(line, "CREATE INDEX "))
                {
                    let name = relation_name(kind, identifier(fields[0]));
                    if line.starts_with("CREATE UNIQUE ") {
                        objects.unique.insert(
                            (relation_name(kind, identifier(fields[2])), name.clone()),
                            key_columns(fields[3..].join(" ").as_str())?,
                        );
                    }
                    objects.names.insert(name);
                } else if let Some(fields) = create_fields(line, "CREATE SEQUENCE ")
                    .or_else(|| create_fields(line, "CREATE TRIGGER "))
                    .or_else(|| create_fields(line, "CREATE VIEW "))
                {
                    objects.names.insert(relation_name(kind, identifier(fields[0])));
                } else if !line.starts_with("--") {
                    let mut fields = line.split_whitespace();
                    let column = fields.next().unwrap_or("");
                    let column_type = fields.next();
                    if kind == DbKind::Sqlite
                        && matches!(column_type, Some("TEXT" | "INTEGER" | "REAL" | "BLOB"))
                        && let Some(collation) = collation_clause(line)
                    {
                        collations.insert((relation_name(kind, table), normalize_key(column)), collation);
                    }
                    if kind.mysql_family()
                        && let Some(fields) = create_fields(line, "CONSTRAINT ")
                        && fields[1..].starts_with(&["FOREIGN", "KEY"])
                    {
                        objects
                            .foreign_keys
                            .insert(identifier(fields[0]).to_ascii_lowercase());
                    }
                    if kind == DbKind::Postgres && line.contains(" AS IDENTITY") {
                        let column = line.split_whitespace().next().unwrap_or("");
                        objects
                            .names
                            .insert(format!("{table}_{}_seq", identifier(column)));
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
                            key_columns(after)?
                        } else {
                            vec![key_column(column)]
                        };
                        objects.unique.insert((relation_name(kind, table), name), cols);
                    } else if let Some(rest) = line.strip_prefix("UNIQUE KEY ") {
                        let (key, columns) = rest
                            .split_once(' ')
                            .ok_or_else(|| Error::table("invalid unique key in pinned schema", table))?;
                        objects.unique.insert(
                            (table.to_owned(), identifier(key).to_owned()),
                            key_columns(columns)?,
                        );
                    }
                }
            }
        }
        if kind == DbKind::Sqlite {
            for ((table, _), columns) in &mut objects.unique {
                for column in columns {
                    column.collation.get_or_insert_with(|| {
                        collations
                            .get(&(table.clone(), column.name.clone()))
                            .cloned()
                            .unwrap_or_else(|| "BINARY".to_owned())
                    });
                }
            }
        }
        Ok(objects)
    }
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

fn key_columns(list: &str) -> Result<Vec<KeyColumn>> {
    let list = list
        .trim()
        .trim_end_matches([',', ';'])
        .strip_prefix('(')
        .and_then(|list| list.strip_suffix(')'))
        .ok_or_else(|| Error::new("invalid key column list in pinned schema"))?;
    Ok(list.split(',').map(key_column).collect())
}

fn collation_clause(sql: &str) -> Option<String> {
    let (_, rest) = sql.split_once(" COLLATE ")?;
    Some(identifier(rest.split_whitespace().next()?).to_ascii_uppercase())
}

fn key_column(key: &str) -> KeyColumn {
    KeyColumn {
        name: normalize_key(key.split_once(" COLLATE ").map_or(key, |(column, _)| column)),
        collation: collation_clause(key),
        prefixed: false,
    }
}

fn normalize_key(key: &str) -> String {
    key.replace("::text", "")
        .replace(['"', '`', '(', ')', ' '], "")
        .to_ascii_lowercase()
}

pub(super) async fn reject_collisions(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    let kind = db.kind();
    let query = match kind {
        DbKind::Postgres => {
            // Triggers are table-local. A trigger on a target table is covered
            // by the table collision itself, not by the trigger's name.
            "
            SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname=current_schema()

            UNION ALL
            SELECT t.typname::text FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
            WHERE n.nspname=current_schema() AND t.typrelid=0"
        }
        DbKind::Sqlite => "SELECT name FROM main.sqlite_schema",
        DbKind::MySql | DbKind::MariaDb => {
            // MySQL 8 and MariaDB 10.6 scope foreign key names to the database.
            // Unlike table-local index names, they can collide on unrelated tables.
            "SELECT CONSTRAINT_NAME FROM information_schema.table_constraints
             WHERE CONSTRAINT_SCHEMA=DATABASE() AND CONSTRAINT_TYPE='FOREIGN KEY'"
        }
    };
    let objects = Objects::from_schema(kind, prefix)?;
    let required = if kind.mysql_family() {
        objects.foreign_keys
    } else {
        let mut names = objects.names;
        names.insert(relation_name(
            kind,
            &format!("{}{}", prefix.as_str(), super::MARKER),
        ));
        names
    };
    for row in db.fetch_all(Sql::new(query)).await? {
        let name = row.text(0)?;
        let name = match kind {
            DbKind::Sqlite | DbKind::MySql | DbKind::MariaDb => name.to_ascii_lowercase(),
            _ => name.to_owned(),
        };
        if required.contains(&name) {
            return Err(Error::new(format!(
                "target namespace is not empty; required schema object {name} already exists"
            )));
        }
    }
    Ok(())
}

pub(super) async fn verify_unique_keys(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    let kind = db.kind();
    // Return one row per key column in key order. Exclude partial or invalid
    // indexes since they cannot enforce the DDL's full-table uniqueness.
    let index_keys = match kind {
        DbKind::Postgres => {
            "
            SELECT t.relname::text, i.relname::text, pg_get_indexdef(i.oid,k.ordinal,false)
            FROM pg_index x JOIN pg_class i ON i.oid=x.indexrelid
                JOIN pg_class t ON t.oid=x.indrelid JOIN pg_namespace n ON n.oid=t.relnamespace
                CROSS JOIN LATERAL generate_series(1,x.indnkeyatts) k(ordinal)
            WHERE n.nspname=current_schema() AND x.indisunique AND x.indisvalid
                AND x.indislive AND x.indisready AND x.indpred IS NULL
            ORDER BY t.relname,i.relname,k.ordinal"
        }
        DbKind::Sqlite => {
            "
            SELECT t.name,CASE WHEN i.origin='pk' THEN 'PRIMARY' ELSE i.name END,c.name,c.coll,c.seqno FROM main.sqlite_schema t
                JOIN pragma_index_list(t.name,'main') i
                JOIN pragma_index_xinfo(i.name,'main') c
            WHERE t.type='table' AND i.[unique]=1 AND i.partial=0 AND c.[key]=1
            UNION ALL
            SELECT t.name,'PRIMARY',c.name,'BINARY',c.pk FROM main.sqlite_schema t
                JOIN pragma_table_info(t.name,'main') c
            WHERE t.type='table' AND c.pk>0
                AND NOT EXISTS (SELECT 1 FROM pragma_index_list(t.name,'main') i WHERE i.origin='pk')
            ORDER BY 1,2,5"
        }
        DbKind::MySql | DbKind::MariaDb => {
            "
            SELECT TABLE_NAME,INDEX_NAME,COLUMN_NAME,IF(SUB_PART IS NULL,0,1) FROM information_schema.statistics
            WHERE TABLE_SCHEMA=DATABASE() AND NON_UNIQUE=0
            ORDER BY TABLE_NAME,INDEX_NAME,SEQ_IN_INDEX"
        }
    };
    let mut actual = BTreeMap::<_, Vec<_>>::new();
    for row in db.fetch_all(Sql::new(index_keys)).await? {
        let key = (relation_name(kind, row.text(0)?), row.text(1)?.to_owned());
        actual.entry(key).or_default().push(KeyColumn {
            name: normalize_key(row.text(2).unwrap_or("")),
            collation: if kind == DbKind::Sqlite {
                row.text(3).ok().map(str::to_ascii_uppercase)
            } else {
                None
            },
            prefixed: kind.mysql_family() && row.integer(3)? != 0,
        });
    }
    for ((table, key), columns) in Objects::from_schema(kind, prefix)?.unique {
        if actual.get(&(table.clone(), key.clone())) != Some(&columns) {
            return Err(Error::new(format!(
                "target is missing required unique key {key} on {table}, or its definition differs"
            )));
        }
    }
    Ok(())
}
