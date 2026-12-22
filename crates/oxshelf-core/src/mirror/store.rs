//! Transactional persistence for Markdown folder claims and their entries.

use sqlx::AssertSqlSafe;

use crate::{
    db::{DbConn, DbRow, FromDbRow, query, query_as, query_scalar},
    models::{EntityKey, EntityType},
    schema::TablePrefix,
};

/// A book's folder mirror claim and its configured front matter identity key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MirrorRow {
    pub(crate) id: u64,
    pub(crate) book_id: u64,
    pub(crate) id_key: String,
}

crate::db::row_projection!(MirrorRow { id, book_id, id_key });

/// A mirror's association between a source item and its wiki entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MirrorEntry {
    pub(crate) mirror_id: u64,
    pub(crate) identity_hash: String,
    pub(crate) identity: String,
    pub(crate) entity: EntityKey,
    pub(crate) source_path: String,
    pub(crate) source_url: Option<String>,
    pub(crate) source_hash: Option<String>,
}

impl FromDbRow for MirrorEntry {
    fn from_row(row: &DbRow) -> sqlx::Result<Self> {
        let entity_type: String = row.try_get("entity_type")?;
        let kind = EntityType::try_from(entity_type).map_err(|error| sqlx::Error::ColumnDecode {
            index: "entity_type".into(),
            source: Box::new(error),
        })?;
        Ok(Self {
            mirror_id: row.try_get("mirror_id")?,
            identity_hash: row.try_get("identity_hash")?,
            identity: row.try_get("identity")?,
            entity: EntityKey::new(row.try_get("entity_id")?, kind),
            source_path: row.try_get("source_path")?,
            source_url: row.try_get("source_url")?,
            source_hash: row.try_get("source_hash")?,
        })
    }
}

/// Calculates the exact-byte database key of an identity such as `path:guide.md`.
pub(crate) fn identity_hash(identity: &str) -> String {
    crate::auth::sha256_hex(identity.as_bytes())
}

/// Loads the claim associated with the book, if present.
pub(crate) async fn load_mirror(
    db: &mut DbConn,
    prefix: &TablePrefix,
    book_id: u64,
) -> sqlx::Result<Option<MirrorRow>> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirrors");
    query_as(AssertSqlSafe(format!(
        "SELECT id,book_id,id_key FROM {table} WHERE book_id=?"
    )))
    .bind(book_id)
    .fetch_optional(db)
    .await
}

/// Creates a claim for a book and returns its generated mirror ID.
pub(crate) async fn insert_mirror(
    db: &mut DbConn,
    prefix: &TablePrefix,
    book_id: u64,
    id_key: &str,
) -> sqlx::Result<u64> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirrors");
    query(AssertSqlSafe(format!(
        "INSERT INTO {table} (book_id,id_key) VALUES (?,?)"
    )))
    .bind(book_id)
    .bind(id_key)
    .insert_id(db)
    .await
}

/// Removes the book's claim, cascading deletion to all of its entries.
pub(crate) async fn delete_mirror(db: &mut DbConn, prefix: &TablePrefix, book_id: u64) -> sqlx::Result<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirrors");
    query(AssertSqlSafe(format!("DELETE FROM {table} WHERE book_id=?")))
        .bind(book_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Loads all source items tracked by the mirror.
pub(crate) async fn load_entries(
    db: &mut DbConn,
    prefix: &TablePrefix,
    mirror_id: u64,
) -> sqlx::Result<Vec<MirrorEntry>> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirror_entries");
    query_as(AssertSqlSafe(format!(
        "SELECT mirror_id,identity_hash,identity,entity_type,entity_id,source_path,source_url,source_hash
         FROM {table} WHERE mirror_id=? ORDER BY identity_hash"
    )))
    .bind(mirror_id)
    .fetch_all(db)
    .await
}

/// Persists a new source-to-entity association with its computed identity hash.
pub(crate) async fn insert_entry(
    db: &mut DbConn,
    prefix: &TablePrefix,
    entry: &MirrorEntry,
) -> sqlx::Result<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirror_entries");
    query(AssertSqlSafe(format!(
        "INSERT INTO {table}
         (mirror_id,identity_hash,identity,entity_type,entity_id,source_path,source_url,source_hash)
         VALUES (?,?,?,?,?,?,?,?)"
    )))
    .bind(entry.mirror_id)
    .bind(identity_hash(&entry.identity))
    .bind(entry.identity.as_str())
    .bind(entry.entity.kind.as_str())
    .bind(entry.entity.id)
    .bind(entry.source_path.as_str())
    .bind(entry.source_url.as_deref())
    .bind(entry.source_hash.as_deref())
    .execute(db)
    .await?;
    Ok(())
}

/// Updates the tracked item. Use its former identity hash when its identity changes.
pub(crate) async fn update_entry(
    db: &mut DbConn,
    prefix: &TablePrefix,
    former_identity_hash: &str,
    entry: &MirrorEntry,
) -> sqlx::Result<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirror_entries");
    query(AssertSqlSafe(format!(
        "UPDATE {table} SET identity_hash=?,identity=?,entity_type=?,entity_id=?,
         source_path=?,source_url=?,source_hash=?,updated_at=CURRENT_TIMESTAMP
         WHERE mirror_id=? AND identity_hash=?"
    )))
    .bind(identity_hash(&entry.identity))
    .bind(entry.identity.as_str())
    .bind(entry.entity.kind.as_str())
    .bind(entry.entity.id)
    .bind(entry.source_path.as_str())
    .bind(entry.source_url.as_deref())
    .bind(entry.source_hash.as_deref())
    .bind(entry.mirror_id)
    .bind(former_identity_hash)
    .execute(db)
    .await?;
    Ok(())
}

/// Removes one source-to-entity association by its mirror and identity hash.
pub(crate) async fn delete_entry(
    db: &mut DbConn,
    prefix: &TablePrefix,
    mirror_id: u64,
    identity_hash: &str,
) -> sqlx::Result<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirror_entries");
    query(AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE mirror_id=? AND identity_hash=?"
    )))
    .bind(mirror_id)
    .bind(identity_hash)
    .execute(db)
    .await?;
    Ok(())
}

/// Looks up an entity's source path via the unique entity key.
pub(crate) async fn mirrored_source_path(
    db: &mut DbConn,
    prefix: &TablePrefix,
    entity: EntityKey,
) -> sqlx::Result<Option<String>> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_mirror_entries");
    query_scalar(AssertSqlSafe(format!(
        "SELECT source_path FROM {table} WHERE entity_type=? AND entity_id=?"
    )))
    .bind(entity.kind.as_str())
    .bind(entity.id)
    .fetch_optional(db)
    .await
}

impl crate::repository::Repository {
    pub(crate) async fn require_mirror_editable(
        &self,
        db: &mut DbConn,
        key: EntityKey,
    ) -> crate::DomainResult<()> {
        if self.mirror_write {
            return Ok(());
        }
        let source_path = match key.kind {
            EntityType::Page | EntityType::Chapter => mirrored_source_path(db, &self.prefix, key).await?,
            EntityType::Book => load_mirror(db, &self.prefix, key.id).await?.map(|_| ".".into()),
            EntityType::Shelf => None,
        };
        match source_path {
            Some(source_path) => Err(crate::DomainError::MirroredReadOnly {
                kind: key.kind,
                source_path,
            }),
            None => Ok(()),
        }
    }

    pub(crate) async fn require_mirror_destination(
        &self,
        db: &mut DbConn,
        book: u64,
        parent: EntityKey,
    ) -> crate::DomainResult<()> {
        self.require_mirror_editable(db, parent).await?;
        if parent.kind != EntityType::Book {
            self.require_mirror_editable(db, EntityKey::new(book, EntityType::Book))
                .await?;
        }
        Ok(())
    }
}

impl crate::repository::Repository {
    /// Returns source information for a visible mirror item or claimed book.
    ///
    /// The book uses a relative root path of `.`.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// if let Some((path, _)) = repo.visible_mirror_source(actor, key).await? {
    ///     println!("Mirrored from {path}");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_mirror_source(
        &self,
        actor: &crate::auth::UserContext,
        key: EntityKey,
    ) -> crate::DomainResult<Option<(String, Option<String>)>> {
        if self.visible_graph_entity(actor, key).await?.is_none() {
            return Ok(None);
        }
        let mut db = self.pool.acquire().await?;
        match key.kind {
            EntityType::Page | EntityType::Chapter => {
                let table = self.table("oxshelf_mirror_entries");
                Ok(query_as(AssertSqlSafe(format!(
                    "SELECT source_path,source_url FROM {table} WHERE entity_type=? AND entity_id=?"
                )))
                .bind(key.kind.as_str())
                .bind(key.id)
                .fetch_optional(&mut db)
                .await?)
            }
            EntityType::Book => Ok(load_mirror(&mut db, &self.prefix, key.id)
                .await?
                .map(|_| (".".into(), None))),
            EntityType::Shelf => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::{DbKind, DbPool},
        schema,
    };
    use futures_util::FutureExt;
    use std::panic::{AssertUnwindSafe, resume_unwind};

    mod multi_engine {
        use crate as oxshelf_core;
        include!("../../tests/common/multi_engine.rs");
    }

    type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

    async fn test_store(kind: DbKind) -> Result {
        let ns = multi_engine::Namespace::create_with_prefix(kind).await?;
        let pool = DbPool::connect(ns.kind, ns.url.as_str(), 2).await?;
        let prefix = ns.prefix("mirror_test_")?;
        let result = AssertUnwindSafe(store_round_trip(&pool, &prefix))
            .catch_unwind()
            .await;
        multi_engine::close(&pool).await;
        let cleanup = ns.clean().await;
        result.unwrap_or_else(|panic| resume_unwind(panic))?;
        cleanup
    }

    #[tokio::test]
    async fn sqlite_store_round_trip() -> Result {
        test_store(DbKind::Sqlite).await
    }

    #[tokio::test]
    #[ignore = "requires TEST_POSTGRES_URL"]
    async fn postgres_store_round_trip() -> Result {
        test_store(DbKind::Postgres).await
    }

    #[tokio::test]
    #[ignore = "requires TEST_MARIADB_URL"]
    async fn mariadb_store_round_trip() -> Result {
        test_store(DbKind::MariaDb).await
    }

    #[tokio::test]
    #[ignore = "requires TEST_MYSQL_URL"]
    async fn mysql_store_round_trip() -> Result {
        test_store(DbKind::MySql).await
    }

    async fn store_round_trip(pool: &DbPool, prefix: &TablePrefix) -> Result {
        schema::migrate_db(pool, prefix).await?;
        let mut tx = pool.begin_write().await?;
        assert!(load_mirror(&mut tx, prefix, 123).await?.is_none());
        let mirror_id = insert_mirror(&mut tx, prefix, 123, "id").await?;
        let mirror = load_mirror(&mut tx, prefix, 123).await?.unwrap();
        assert_eq!(
            (mirror.id, mirror.book_id, mirror.id_key.as_str()),
            (mirror_id, 123, "id")
        );

        let mut entry = MirrorEntry {
            mirror_id,
            identity_hash: String::new(),
            identity: format!("path:{}.md", "a".repeat(992)),
            entity: EntityKey::new(1, EntityType::Page),
            source_path: "guide.md".into(),
            source_url: None,
            source_hash: Some("f".repeat(64)),
        };
        entry.identity_hash = identity_hash(&entry.identity);
        assert_eq!(entry.identity.len(), 1_000);
        assert_eq!(
            identity_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        insert_entry(&mut tx, prefix, &entry).await?;
        assert_eq!(load_entries(&mut tx, prefix, mirror_id).await?, [entry.clone()]);
        tx.commit().await?;
        let mut tx = pool.begin_write().await?;
        let mut duplicate = entry.clone();
        duplicate.identity = "id:duplicate".into();
        duplicate.identity_hash = identity_hash(&duplicate.identity);
        assert!(
            insert_entry(&mut tx, prefix, &duplicate)
                .await
                .unwrap_err()
                .as_database_error()
                .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
        );
        tx.rollback().await?;
        let mut tx = pool.begin_write().await?;
        assert_eq!(
            mirrored_source_path(&mut tx, prefix, entry.entity)
                .await?
                .as_deref(),
            Some("guide.md")
        );

        let former = entry.clone();
        entry.identity = "id:guide".into();
        entry.identity_hash = identity_hash(&entry.identity);
        entry.entity = EntityKey::new(3, EntityType::Chapter);
        entry.source_path = "new-guide.md".into();
        entry.source_url = Some("https://example.test/new-guide.md".into());
        entry.source_hash = None;
        update_entry(&mut tx, prefix, &former.identity_hash, &entry).await?;
        assert_eq!(load_entries(&mut tx, prefix, mirror_id).await?, [entry.clone()]);
        assert!(
            mirrored_source_path(&mut tx, prefix, former.entity)
                .await?
                .is_none()
        );
        assert_eq!(
            mirrored_source_path(&mut tx, prefix, entry.entity)
                .await?
                .as_deref(),
            Some("new-guide.md")
        );
        delete_entry(&mut tx, prefix, mirror_id, &entry.identity_hash).await?;
        assert!(load_entries(&mut tx, prefix, mirror_id).await?.is_empty());
        insert_entry(&mut tx, prefix, &entry).await?;
        delete_mirror(&mut tx, prefix, mirror.book_id).await?;
        assert!(load_entries(&mut tx, prefix, mirror_id).await?.is_empty());
        assert!(load_mirror(&mut tx, prefix, mirror.book_id).await?.is_none());
        tx.commit().await?;
        Ok(())
    }
}
