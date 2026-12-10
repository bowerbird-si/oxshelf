use super::{BookSorter, SortRuleOperation};
use crate::db::DbConn;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    permissions::Permission,
    repository::Repository,
    settings::{SettingsRepo, integer},
};
use serde::Serialize;
use sqlx::AssertSqlSafe;

/// A persisted sort rule together with the number of books currently assigned to it.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SortRule {
    /// Database ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Comma-separated BookStack operation names.
    pub sequence: String,
    /// Number of books using this rule.
    pub books_count: u64,
}
crate::db::row_projection!(SortRule {
    id,
    name,
    sequence,
    books_count,
});

impl SortRule {
    /// Parses the stored operation sequence, ignoring obsolete/unrecognized operations.
    pub fn operations(&self) -> Vec<SortRuleOperation> {
        self.sequence.split(',').filter_map(|s| s.parse().ok()).collect()
    }
}

/// Sort rule configuration and assignment metadata.
pub struct SortRules<'a>(&'a Repository);

impl<'a> SortRules<'a> {
    /// Binds the rule store to the repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Lists available rules by name.
    pub async fn list(&self) -> DomainResult<Vec<SortRule>> {
        Ok(
            crate::db::query_as(AssertSqlSafe(select(self.0, "ORDER BY s.name,s.id")))
                .fetch_all(&self.0.pool)
                .await?,
        )
    }

    /// Loads a rule or returns NotFound.
    pub async fn get(&self, id: u32) -> DomainResult<SortRule> {
        rule_on(self.0, &mut self.0.pool.acquire().await?, id)
            .await?
            .ok_or(DomainError::NotFound)
    }

    /// Creates or updates a rule. A changed sequence reorders all its assigned books atomically.
    pub async fn save(
        &self,
        actor: &UserContext,
        id: Option<u32>,
        name: &str,
        sequence: &str,
    ) -> DomainResult<u32> {
        actor.require(Permission::SettingsManage)?;
        let repo = self.0;
        let table = repo.table("sort_rules");
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "sort rule name must be between 1 and 191 characters",
            ));
        }
        // Match upstream's filtering of unknown operations before storing the sequence.
        let ops: Vec<SortRuleOperation> = sequence.split(',').filter_map(|s| s.parse().ok()).collect();
        let sequence = ops.iter().map(|op| op.as_str()).collect::<Vec<_>>().join(",");
        if sequence.is_empty() || sequence.len() > u16::MAX as usize {
            return Err(DomainError::Invalid("invalid sort rule sequence"));
        }
        let mut tx = repo.begin_domain_transaction().await?;
        let (id, event) = if let Some(id) = id {
            let previous = rule_on(repo, tx.conn(), id).await?.ok_or(DomainError::NotFound)?;
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET name=?,sequence=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
            )))
            .bind(name)
            .bind(&sequence)
            .bind(id)
            .execute(tx.conn())
            .await?;
            if previous.sequence != sequence {
                let containers = repo.table("entity_container_data");
                let entities = repo.table("entities");
                let books: Vec<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
                    "SELECT e.id FROM {containers} c JOIN {entities} e ON e.id=c.entity_id AND e.type=c.entity_type WHERE c.sort_rule_id=? AND e.type='book' AND e.deleted_at IS NULL ORDER BY e.id"
                )))
                .bind(id).fetch_all(tx.conn()).await?;
                for book in books {
                    BookSorter::new(repo).auto_sort(tx.conn(), book, &ops).await?;
                }
            }
            (id, "sort_rule_update")
        } else {
            let id = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (name,sequence,created_at,updated_at) VALUES (?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(name)
            .bind(&sequence)
            .insert_id(tx.conn())
            .await?
            ;
            (
                u32::try_from(id).map_err(|_| DomainError::Invalid("sort rule ID is out of range"))?,
                "sort_rule_create",
            )
        };
        let mut activity = repo
            .record_activity_on(tx.conn(), actor.id(), event, (u64::from(id), "sort-rule"), name)
            .await?;
        activity.related_item = Some(serde_json::json!({"id":id,"name":name,"sequence":sequence}));
        activity.related_path = sort_rule_path(id);
        tx.commit_with_activities([&activity]).await?;
        Ok(id)
    }

    pub(crate) async fn assign_default_on(&self, db: &mut DbConn, book: u64) -> DomainResult<()> {
        let repo = self.0;
        let settings = SettingsRepo::new(repo);
        let id = integer(&settings.get_on(db, "sorting-book-default").await?)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or_default();
        if let Some(rule) = rule_on(repo, db, id).await? {
            let table = repo.table("entity_container_data");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET sort_rule_id=? WHERE entity_type='book' AND entity_id=?"
            )))
            .bind(rule.id)
            .bind(book)
            .execute(&mut *db)
            .await?;
        }
        Ok(())
    }

    /// Persists the sorting category's default rule and list sizes.
    pub async fn configure(
        &self,
        actor: &UserContext,
        default: Option<u32>,
        limits: &[(String, u16)],
    ) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let repo = self.0;
        let settings = SettingsRepo::new(repo);
        let mut tx = repo.begin_domain_transaction().await?;
        if let Some(id) = default {
            if id != 0 && rule_on(repo, tx.conn(), id).await?.is_none() {
                return Err(DomainError::Invalid("unknown default book sort rule"));
            }
            settings
                .set_on(tx.conn(), "sorting-book-default", &serde_json::json!(id))
                .await?;
        }
        for (key, value) in limits {
            if !matches!(
                key.as_str(),
                "lists-page-count-shelves" | "lists-page-count-books" | "lists-page-count-search"
            ) || !(1..=1000).contains(value)
            {
                return Err(DomainError::Invalid("invalid list page count"));
            }
            settings.set_on(tx.conn(), key, &serde_json::json!(value)).await?;
        }
        tx.commit().await
    }

    /// Deletes a rule. Returns false if an assigned/default rule still needs confirmation.
    pub async fn delete(&self, actor: &UserContext, id: u32, confirmed: bool) -> DomainResult<bool> {
        actor.require(Permission::SettingsManage)?;
        let repo = self.0;
        let mut tx = repo.begin_domain_transaction().await?;
        let rule = rule_on(repo, tx.conn(), id).await?.ok_or(DomainError::NotFound)?;
        let keys = SettingsRepo::new(repo);
        let default = integer(&keys.get_on(tx.conn(), "sorting-book-default").await?) == Some(i64::from(id));
        if (rule.books_count > 0 || default) && !confirmed {
            tx.rollback().await?;
            return Ok(false);
        }
        let containers = repo.table("entity_container_data");
        let table = repo.table("sort_rules");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {containers} SET sort_rule_id=NULL WHERE sort_rule_id=?"
        )))
        .bind(id)
        .execute(tx.conn())
        .await?;
        if default {
            let settings = repo.table("settings");
            crate::db::query(AssertSqlSafe(format!(
                "DELETE FROM {settings} WHERE setting_key='sorting-book-default'"
            )))
            .execute(tx.conn())
            .await?;
        }
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(tx.conn())
            .await?;
        let mut activity = repo
            .record_activity_on(
                tx.conn(),
                actor.id(),
                "sort_rule_delete",
                (u64::from(id), "sort-rule"),
                &rule.name,
            )
            .await?;
        activity.related_item = Some(serde_json::json!({"id":id,"name":rule.name,"sequence":rule.sequence}));
        activity.related_path = sort_rule_path(id);
        tx.commit_with_activities([&activity]).await?;
        Ok(true)
    }
}

fn select(repo: &Repository, tail: &'static str) -> String {
    let table = repo.table("sort_rules");
    let containers = repo.table("entity_container_data");
    format!(
        "SELECT s.id,s.name,s.sequence,(SELECT COUNT(*) FROM {containers} c WHERE c.entity_type='book' AND c.sort_rule_id=s.id) AS books_count FROM {table} s {tail}"
    )
}

pub(super) async fn rule_on(repo: &Repository, db: &mut DbConn, id: u32) -> DomainResult<Option<SortRule>> {
    if id == 0 {
        return Ok(None);
    }
    Ok(crate::db::query_as(AssertSqlSafe(select(repo, "WHERE s.id=?")))
        .bind(id)
        .fetch_optional(&mut *db)
        .await?)
}

fn sort_rule_path(id: u32) -> Vec<String> {
    vec![
        "settings".into(),
        "sorting".into(),
        "rules".into(),
        id.to_string(),
    ]
}
