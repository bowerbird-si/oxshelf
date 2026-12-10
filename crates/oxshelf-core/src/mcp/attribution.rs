//! Server-derived attribution for revisions and audit activity.

use crate::db::DbConn;
use crate::db::QueryBuilder;
use sqlx::{AssertSqlSafe, FromRow};
use std::{collections::BTreeMap, future::Future};

use crate::repository::Repository;

/// The trust classification of an authenticated MCP client.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum McpClientVerdict {
    /// A recognized client identity, not merely a matching display name.
    Verified,
    /// A locally installed program with a self-asserted name.
    LocalProgram,
    /// A remote client without a recognized identity.
    Unreviewed,
    /// An unverified client whose name resembles a protected identity.
    Lookalike,
}

impl McpClientVerdict {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::LocalProgram => "local_program",
            Self::Unreviewed => "unreviewed",
            Self::Lookalike => "lookalike",
        }
    }
}

impl TryFrom<String> for McpClientVerdict {
    type Error = sqlx::Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "verified" => Ok(Self::Verified),
            "local_program" => Ok(Self::LocalProgram),
            "unreviewed" => Ok(Self::Unreviewed),
            "lookalike" => Ok(Self::Lookalike),
            _ => Err(sqlx::Error::Protocol("invalid MCP client verdict".to_owned())),
        }
    }
}

/// The immutable client snapshot recorded alongside an MCP mutation.
///
/// Construct this from trusted OAuth state, never from tool arguments.
#[derive(Clone, Debug, Eq, PartialEq, FromRow)]
pub struct McpAttribution {
    /// The OAuth grant ID, absent if its database row has been deleted.
    pub grant_id: Option<String>,
    /// Public client identifier.
    pub client_id: String,
    /// Verified name or self-asserted display name.
    pub client_name: String,
    /// Metadata or registration host where applicable.
    pub client_host: String,
    /// Server-assigned analytics family.
    pub client_family: String,
    /// Server-computed client trust level.
    #[sqlx(try_from = "String")]
    pub client_verdict: McpClientVerdict,
}
crate::db::row_projection!(McpAttribution {
    grant_id,
    client_id,
    client_name,
    client_host,
    client_family,
    client_verdict => (try_from = String),
});

impl McpAttribution {
    /// Describes who acted without presenting an unverified claim as a trusted identity.
    pub fn format_actor_label(&self, user_name: &str) -> String {
        let name = &self.client_name;
        let host = &self.client_host;
        let client = match self.client_verdict {
            McpClientVerdict::Verified => name.clone(),
            McpClientVerdict::LocalProgram => format!("{name} (local program)"),
            McpClientVerdict::Unreviewed => format!("{host} (unverified, claimed '{name}')"),
            McpClientVerdict::Lookalike => format!("{host} (unverified look-alike)"),
        };
        format!("by {client} on behalf of {user_name}")
    }
}

tokio::task_local! {
    static MCP_ATTRIBUTION: McpAttribution;
}

/// Applies a trusted snapshot to database mutations in the supplied future.
///
/// The scope does not propagate to spawned tasks.
pub async fn with_mcp_attribution<T>(attr: McpAttribution, future: impl Future<Output = T>) -> T {
    MCP_ATTRIBUTION.scope(attr, future).await
}

#[derive(Clone, Copy)]
pub(crate) enum Target {
    Revision,
    Activity,
}

impl Target {
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Revision => ("mcp_revision_attributions", "revision_id"),
            Self::Activity => ("mcp_activity_attributions", "activity_id"),
        }
    }
}

impl Repository {
    pub(crate) async fn insert_mcp_attribution(
        &self,
        db: &mut DbConn,
        target: Target,
        id: u64,
    ) -> sqlx::Result<()> {
        let Ok(attr) = MCP_ATTRIBUTION.try_with(Clone::clone) else {
            return Ok(());
        };
        let (table, key) = target.names();
        let table = self.table(table);
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} ({key}, grant_id, client_id, client_name, client_host,
             client_family, client_verdict) VALUES (?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(id)
        .bind(attr.grant_id)
        .bind(attr.client_id)
        .bind(attr.client_name)
        .bind(attr.client_host)
        .bind(attr.client_family)
        .bind(attr.client_verdict.as_str())
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    /// Fetches attributed revisions from an already visibility-checked set of revision IDs.
    pub async fn revision_attributions(&self, ids: &[u32]) -> sqlx::Result<BTreeMap<u32, McpAttribution>> {
        self.mcp_attributions(Target::Revision, ids).await
    }

    /// Fetches the attribution for an already visibility-checked revision.
    pub async fn revision_attribution(&self, id: u32) -> sqlx::Result<Option<McpAttribution>> {
        Ok(self.revision_attributions(&[id]).await?.remove(&id))
    }

    /// Fetches attribution for already visibility-checked audit activity IDs.
    pub async fn activity_attributions(&self, ids: &[u32]) -> sqlx::Result<BTreeMap<u32, McpAttribution>> {
        self.mcp_attributions(Target::Activity, ids).await
    }

    async fn mcp_attributions(
        &self,
        target: Target,
        ids: &[u32],
    ) -> sqlx::Result<BTreeMap<u32, McpAttribution>> {
        #[derive(FromRow)]
        struct Entry {
            record_id: u32,
            #[sqlx(flatten)]
            attr: McpAttribution,
        }
        crate::db::row_projection!(Entry {
            record_id,
            attr => (flatten),
        });

        let (table, key) = target.names();
        let table = self.table(table);
        let mut out = BTreeMap::new();
        for ids in ids.chunks(1000) {
            let mut query = QueryBuilder::new(format!(
                "SELECT {key} AS record_id, grant_id, client_id, client_name, client_host,
                 client_family, client_verdict FROM {table} WHERE {key} IN ("
            ));
            let mut entries = query.separated(", ");
            for id in ids {
                entries.push_bind(id);
            }
            entries.push_unseparated(")");
            match query.build_query_as::<Entry>().fetch_all(&self.pool).await {
                Ok(rows) => out.extend(rows.into_iter().map(|row| (row.record_id, row.attr))),
                // Read-only tooling can open a pure BookStack database.
                Err(sqlx::Error::Database(err))
                    if matches!(err.code().as_deref(), Some("42S02" | "42P01"))
                        || (self.kind() == crate::db::DbKind::Sqlite
                            && err.message().starts_with("no such table: ")) =>
                {
                    return Ok(BTreeMap::new());
                }
                Err(err) => return Err(err),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_visibly_distinguish_claimed_and_verified_names() {
        for (client_verdict, label) in [
            (McpClientVerdict::Verified, "by Claude on behalf of Alice"),
            (
                McpClientVerdict::LocalProgram,
                "by Claude (local program) on behalf of Alice",
            ),
            (
                McpClientVerdict::Unreviewed,
                "by agent.example.test (unverified, claimed 'Claude') on behalf of Alice",
            ),
            (
                McpClientVerdict::Lookalike,
                "by agent.example.test (unverified look-alike) on behalf of Alice",
            ),
        ] {
            let attribution = McpAttribution {
                grant_id: None,
                client_id: "client".to_owned(),
                client_name: "Claude".to_owned(),
                client_host: "agent.example.test".to_owned(),
                client_family: "other".to_owned(),
                client_verdict,
            };
            assert_eq!(attribution.format_actor_label("Alice"), label);
        }
    }
}
