use sqlx::{AssertSqlSafe, Connection, MySqlConnection};

use crate::{db::DbKind, schema::TablePrefix};

const PERMISSION: &str = "2026_12_08_000001_add_access_mcp_permission";
const OAUTH: &str = "2026_12_08_000002_create_mcp_oauth_tables";
const TOKEN_SCOPES: &str = "2026_12_08_000004_add_mcp_token_scopes";
const GRANT_IDENTITIES: &str = "2026_12_08_000004_create_mcp_grant_identities_table";
const ATTRIBUTION: &str = "2026_12_08_000003_create_mcp_attribution_tables";

pub(crate) const KNOWLEDGE_GRAPH: &str = "2026_12_10_000001_create_knowledge_graph_tables";

pub(crate) const STATUS_AUDIT: &str = "2026_12_10_000002_add_page_extension_status_audit";

pub(crate) const BLOCK_DOCS: &str = "2026_12_10_000003_add_block_editor_docs";

pub(crate) const PAGE_EMBEDDINGS: &str = "2026_12_11_000001_create_page_embeddings_table";

pub(crate) const WEBHOOK_SIGNING_DIGESTS: &str = "2026_12_11_000002_add_signed_webhooks_and_digests";

pub(crate) const MARKDOWN_MIRRORS: &str = "2026_12_19_000001_create_markdown_mirror_tables";

const STATUS_AUDIT_COLUMNS: &[(&str, &str)] = &[
    ("status_updated_at", "TIMESTAMP(6) NULL"),
    ("status_updated_by", "INT UNSIGNED NULL"),
];

fn doc_columns(collation: &str) -> [(&'static str, String); 4] {
    [
        ("doc", "LONGTEXT NULL".into()),
        ("doc_schema_version", "INT UNSIGNED NULL".into()),
        ("doc_source_hash", format!("VARCHAR(64) COLLATE {collation} NULL")),
        ("draft_generation", "BIGINT UNSIGNED NOT NULL DEFAULT 0".into()),
    ]
}

pub(crate) fn migration_names() -> (&'static [&'static str], &'static str) {
    (
        &[
            PERMISSION,
            OAUTH,
            ATTRIBUTION,
            GRANT_IDENTITIES,
            TOKEN_SCOPES,
            KNOWLEDGE_GRAPH,
            STATUS_AUDIT,
            BLOCK_DOCS,
            PAGE_EMBEDDINGS,
            WEBHOOK_SIGNING_DIGESTS,
            MARKDOWN_MIRRORS,
        ],
        PERMISSION,
    )
}

pub(crate) async fn migrate(db: &mut MySqlConnection, prefix: &TablePrefix) -> sqlx::Result<()> {
    let (_, required, available) = crate::schema::check_oauth_database(db).await?;
    let collation = required.filter(|_| available).ok_or_else(|| {
        sqlx::Error::Protocol(
            "OxShelf migrations require MySQL 8.0+ or MariaDB 10.6+ with the MCP binary collation".into(),
        )
    })?;
    let ledger = prefix.table("oxshelf_migrations");
    sqlx::query(AssertSqlSafe(ledger_ddl(prefix)))
        .execute(&mut *db)
        .await?;
    let applied: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!("SELECT migration FROM {ledger}")))
        .fetch_all(&mut *db)
        .await?;
    let (known, _) = migration_names();
    let known_set: std::collections::BTreeSet<&str> = known.iter().copied().collect();
    let applied_set: std::collections::BTreeSet<&str> = applied.iter().map(String::as_str).collect();
    if applied_set.len() != applied.len() || !applied_set.is_subset(&known_set) {
        return Err(sqlx::Error::Protocol(
            "oxshelf_migrations ledger contains unknown or duplicate migration rows".into(),
        ));
    }
    let record = format!("INSERT INTO {ledger} (migration) VALUES (?)");
    if !applied.iter().any(|name| name == PERMISSION) {
        let permissions = prefix.table("role_permissions");
        let pivot = prefix.table("permission_role");
        let mut tx = db.begin().await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT IGNORE INTO {permissions} (name, created_at, updated_at) VALUES ('access-mcp', NOW(), NOW())"
        )))
        .execute(&mut *tx)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT IGNORE INTO {pivot} (permission_id, role_id)
             SELECT mcp.id, rp.role_id FROM {pivot} rp
             JOIN {permissions} api ON api.id=rp.permission_id
             JOIN {permissions} mcp ON mcp.name='access-mcp'
             WHERE api.name='access-api'"
        )))
        .execute(&mut *tx)
        .await?;
        sqlx::query(AssertSqlSafe(record.as_str()))
            .bind(PERMISSION)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }

    // DDL auto-commits. A failed/interrupted batch can restart at the first missing table.
    for (name, ddl) in [
        (OAUTH, OAUTH_DDL),
        (ATTRIBUTION, ATTRIBUTION_DDL),
        (GRANT_IDENTITIES, GRANT_IDENTITIES_DDL),
        (KNOWLEDGE_GRAPH, KNOWLEDGE_GRAPH_DDL),
        (PAGE_EMBEDDINGS, PAGE_EMBEDDINGS_DDL),
        (WEBHOOK_SIGNING_DIGESTS, WEBHOOK_SIGNING_DIGESTS_DDL),
    ] {
        if applied.iter().any(|applied| applied == name) {
            continue;
        }
        for table in ddl {
            sqlx::query(AssertSqlSafe(table_ddl(prefix, table, collation)))
                .execute(&mut *db)
                .await?;
        }
        sqlx::query(AssertSqlSafe(record.as_str()))
            .bind(name)
            .execute(&mut *db)
            .await?;
    }
    if !applied.iter().any(|name| name == TOKEN_SCOPES) {
        let table = prefix.table("mcp_tokens");
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.columns
             WHERE table_schema=DATABASE() AND table_name=? AND column_name='scopes')",
        )
        .bind(table.trim_matches('`'))
        .fetch_one(&mut *db)
        .await?;
        if !exists {
            sqlx::query(AssertSqlSafe(format!(
                "ALTER TABLE {table} ADD COLUMN scopes JSON NULL"
            )))
            .execute(&mut *db)
            .await?;
        }
        sqlx::query(AssertSqlSafe(record.as_str()))
            .bind(TOKEN_SCOPES)
            .execute(&mut *db)
            .await?;
    }
    for (batch, columns) in [
        (
            STATUS_AUDIT,
            STATUS_AUDIT_COLUMNS
                .iter()
                .map(|&(n, d)| (n, d.to_owned()))
                .collect::<Vec<_>>(),
        ),
        (BLOCK_DOCS, doc_columns(collation).into()),
    ] {
        if applied.iter().any(|name| name == batch) {
            continue;
        }
        if batch == BLOCK_DOCS {
            for table in REVISION_DOC_DDL {
                sqlx::query(AssertSqlSafe(table_ddl(prefix, table, collation)))
                    .execute(&mut *db)
                    .await?;
            }
        }
        let table = prefix.table("oxshelf_page_extensions");
        for (name, definition) in columns {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns
                 WHERE table_schema=DATABASE() AND table_name=? AND column_name=?)",
            )
            .bind(table.trim_matches('`'))
            .bind(name)
            .fetch_one(&mut *db)
            .await?;
            if !exists {
                sqlx::query(AssertSqlSafe(format!(
                    "ALTER TABLE {table} ADD COLUMN {name} {definition}"
                )))
                .execute(&mut *db)
                .await?;
            }
        }
        sqlx::query(AssertSqlSafe(record.as_str()))
            .bind(batch)
            .execute(&mut *db)
            .await?;
    }
    if !applied.iter().any(|name| name == MARKDOWN_MIRRORS) {
        for table in MARKDOWN_MIRRORS_DDL {
            sqlx::query(AssertSqlSafe(table_ddl(prefix, table, collation)))
                .execute(&mut *db)
                .await?;
        }
        sqlx::query(AssertSqlSafe(record.as_str()))
            .bind(MARKDOWN_MIRRORS)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

// Provision the current physical schema without recording batches or granting permissions.
pub(crate) async fn create_unseeded(db: &mut crate::db::DbConn, prefix: &TablePrefix) -> sqlx::Result<()> {
    let kind = db.kind();
    if !kind.mysql_family() {
        return Err(sqlx::Error::Protocol("expected MySQL-family backend".into()));
    }
    let timestamp_precision = |ddl: String| {
        ddl.replace(
            "TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP",
            "TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)",
        )
    };
    for ddl in cutover_ddl(prefix, kind) {
        db.run_ddl(timestamp_precision(ddl)).await?;
    }
    Ok(())
}

pub(crate) fn cutover_ddl(prefix: &TablePrefix, kind: DbKind) -> impl Iterator<Item = String> + '_ {
    let tokens = prefix.table("mcp_tokens");
    let extensions = prefix.table("oxshelf_page_extensions");
    std::iter::once(ledger_ddl(prefix))
        .chain(
            [
                OAUTH_DDL,
                ATTRIBUTION_DDL,
                GRANT_IDENTITIES_DDL,
                KNOWLEDGE_GRAPH_DDL,
                REVISION_DOC_DDL,
                PAGE_EMBEDDINGS_DDL,
                WEBHOOK_SIGNING_DIGESTS_DDL,
            ]
            .into_iter()
            .flatten()
            .map(move |table| table_ddl(prefix, table, kind.exact_collation())),
        )
        .chain(std::iter::once(format!(
            "ALTER TABLE {tokens} ADD COLUMN scopes JSON NULL"
        )))
        .chain(
            STATUS_AUDIT_COLUMNS
                .iter()
                .map(|&(n, d)| (n, d.to_owned()))
                .chain(doc_columns(kind.exact_collation()))
                .map(move |(name, definition)| {
                    format!("ALTER TABLE {extensions} ADD COLUMN {name} {definition}")
                }),
        )
        .chain(
            MARKDOWN_MIRRORS_DDL
                .iter()
                .map(move |table| table_ddl(prefix, table, kind.exact_collation())),
        )
}

fn ledger_ddl(prefix: &TablePrefix) -> String {
    let ledger = prefix.table("oxshelf_migrations");
    format!(
        "CREATE TABLE IF NOT EXISTS {ledger} (
         migration VARCHAR(191) PRIMARY KEY,
         applied_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP) ENGINE=InnoDB"
    )
}

fn table_ddl(prefix: &TablePrefix, ddl: &str, collation: &str) -> String {
    let ddl = ddl.replace("__P__", prefix.as_str());
    format!("CREATE TABLE IF NOT EXISTS {ddl} ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE={collation}")
}

// Explicit defaults prevent older MariaDB's implicit ON UPDATE behavior
// for the first non-null TIMESTAMP column. Usage and rotation must not move expiry.
const OAUTH_DDL: &[&str] = &[
    "`__P__mcp_oauth_clients` (
        id CHAR(26) PRIMARY KEY, client_id VARCHAR(512) NOT NULL,
        registration VARCHAR(8) NOT NULL, name VARCHAR(120), client_uri VARCHAR(512),
        logo_uri VARCHAR(512), redirect_uris JSON NOT NULL, family VARCHAR(32) NOT NULL,
        metadata_fetched_at TIMESTAMP(6) NULL, last_used_at TIMESTAMP(6) NULL,
        created_at TIMESTAMP(6) NULL, updated_at TIMESTAMP(6) NULL,
        UNIQUE KEY `__P__mcp_client_id_unique` (client_id)
    )",
    "`__P__mcp_grants` (
        id CHAR(26) PRIMARY KEY, mcp_oauth_client_id CHAR(26) NOT NULL, user_id INT UNSIGNED NOT NULL,
        scopes JSON NOT NULL, family VARCHAR(32) NOT NULL, last_used_at TIMESTAMP(6) NULL,
        revoked_at TIMESTAMP(6) NULL, created_at TIMESTAMP(6) NULL, updated_at TIMESTAMP(6) NULL,
        KEY `__P__mcp_grant_user_revoked_idx` (user_id, revoked_at),
        CONSTRAINT `__P__mcp_grant_client_fk` FOREIGN KEY (mcp_oauth_client_id)
            REFERENCES `__P__mcp_oauth_clients` (id) ON DELETE CASCADE,
        CONSTRAINT `__P__mcp_grant_user_fk` FOREIGN KEY (user_id)
            REFERENCES `__P__users` (id) ON DELETE CASCADE
    )",
    "`__P__mcp_authorization_requests` (
        id CHAR(26) PRIMARY KEY, mcp_oauth_client_id CHAR(26) NOT NULL,
        redirect_uri TEXT NOT NULL, state TEXT, code_challenge VARCHAR(128) NOT NULL,
        scopes JSON NOT NULL, resource VARCHAR(512), expires_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        created_at TIMESTAMP(6) NULL, updated_at TIMESTAMP(6) NULL,
        KEY `__P__mcp_request_expiry_idx` (expires_at),
        CONSTRAINT `__P__mcp_request_client_fk` FOREIGN KEY (mcp_oauth_client_id)
            REFERENCES `__P__mcp_oauth_clients` (id) ON DELETE CASCADE
    )",
    "`__P__mcp_authorization_codes` (
        id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, code_hash CHAR(64) NOT NULL,
        mcp_grant_id CHAR(26) NOT NULL, redirect_uri TEXT NOT NULL, code_challenge VARCHAR(128) NOT NULL,
        resource VARCHAR(512), scopes JSON NOT NULL, expires_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        used_at TIMESTAMP(6) NULL, created_at TIMESTAMP(6) NULL, updated_at TIMESTAMP(6) NULL,
        UNIQUE KEY `__P__mcp_code_hash_unique` (code_hash),
        KEY `__P__mcp_code_expiry_idx` (expires_at),
        CONSTRAINT `__P__mcp_code_grant_fk` FOREIGN KEY (mcp_grant_id)
            REFERENCES `__P__mcp_grants` (id) ON DELETE CASCADE
    )",
    "`__P__mcp_tokens` (
        id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, mcp_grant_id CHAR(26) NOT NULL,
        mcp_authorization_code_id BIGINT UNSIGNED, access_hash CHAR(64) NOT NULL,
        access_expires_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6), refresh_hash CHAR(64), refresh_expires_at TIMESTAMP(6) NULL,
        replaced_by_id BIGINT UNSIGNED, rotated_at TIMESTAMP(6) NULL, revoked_at TIMESTAMP(6) NULL,
        created_at TIMESTAMP(6) NULL, updated_at TIMESTAMP(6) NULL,
        UNIQUE KEY `__P__mcp_token_access_unique` (access_hash),
        UNIQUE KEY `__P__mcp_token_refresh_unique` (refresh_hash),
        KEY `__P__mcp_token_expiry_idx` (refresh_expires_at),
        CONSTRAINT `__P__mcp_token_grant_fk` FOREIGN KEY (mcp_grant_id)
            REFERENCES `__P__mcp_grants` (id) ON DELETE CASCADE,
        CONSTRAINT `__P__mcp_token_code_fk` FOREIGN KEY (mcp_authorization_code_id)
            REFERENCES `__P__mcp_authorization_codes` (id) ON DELETE SET NULL
    )",
];

const ATTRIBUTION_DDL: &[&str] = &[
    "`__P__mcp_revision_attributions` (
        revision_id INT UNSIGNED PRIMARY KEY, grant_id CHAR(26),
        client_id VARCHAR(512) NOT NULL, client_name VARCHAR(120) NOT NULL,
        client_host VARCHAR(255) NOT NULL DEFAULT '', client_family VARCHAR(32) NOT NULL,
        client_verdict VARCHAR(24) NOT NULL, created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
        CONSTRAINT `__P__mcp_revision_attribution_fk` FOREIGN KEY (revision_id)
            REFERENCES `__P__page_revisions` (id) ON DELETE CASCADE,
        CONSTRAINT `__P__mcp_revision_grant_fk` FOREIGN KEY (grant_id)
            REFERENCES `__P__mcp_grants` (id) ON DELETE SET NULL
    )",
    "`__P__mcp_activity_attributions` (
        activity_id INT UNSIGNED PRIMARY KEY, grant_id CHAR(26),
        client_id VARCHAR(512) NOT NULL, client_name VARCHAR(120) NOT NULL,
        client_host VARCHAR(255) NOT NULL DEFAULT '', client_family VARCHAR(32) NOT NULL,
        client_verdict VARCHAR(24) NOT NULL, created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
        CONSTRAINT `__P__mcp_activity_attribution_fk` FOREIGN KEY (activity_id)
            REFERENCES `__P__activities` (id) ON DELETE CASCADE,
        CONSTRAINT `__P__mcp_activity_grant_fk` FOREIGN KEY (grant_id)
            REFERENCES `__P__mcp_grants` (id) ON DELETE SET NULL
    )",
];

const GRANT_IDENTITIES_DDL: &[&str] = &["`__P__mcp_grant_identities` (
    grant_id CHAR(26) PRIMARY KEY,
    client_name VARCHAR(120) NOT NULL,
    client_host VARCHAR(255) NOT NULL DEFAULT '',
    client_verdict VARCHAR(24) NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT `__P__mcp_gid_fk` FOREIGN KEY (grant_id)
        REFERENCES `__P__mcp_grants` (id) ON DELETE CASCADE
)"];

const KNOWLEDGE_GRAPH_DDL: &[&str] = &[
    "`__P__oxshelf_page_extensions` (
        page_id BIGINT UNSIGNED PRIMARY KEY,
        parent_page_id BIGINT UNSIGNED NULL,
        workflow_status VARCHAR(24) CHECK (workflow_status IN ('verified','in_review','outdated','draft')),
        frontmatter JSON NULL,
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        KEY `__P__oxshelf_page_ext_parent_idx` (parent_page_id),
        KEY `__P__oxshelf_page_ext_status_idx` (workflow_status),
        CONSTRAINT `__P__oxshelf_page_ext_page_fk` FOREIGN KEY (page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE,
        CONSTRAINT `__P__oxshelf_page_ext_parent_fk` FOREIGN KEY (parent_page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE SET NULL
    )",
    "`__P__oxshelf_page_ancestors` (
        ancestor_page_id BIGINT UNSIGNED NOT NULL,
        descendant_page_id BIGINT UNSIGNED NOT NULL,
        depth SMALLINT NOT NULL CHECK (depth BETWEEN 1 AND 16),
        PRIMARY KEY (ancestor_page_id, descendant_page_id),
        KEY `__P__oxshelf_ancestor_depth_idx` (descendant_page_id, depth),
        CONSTRAINT `__P__oxshelf_ancestor_page_fk` FOREIGN KEY (ancestor_page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE,
        CONSTRAINT `__P__oxshelf_descendant_page_fk` FOREIGN KEY (descendant_page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE
    )",
    "`__P__oxshelf_wikilinks` (
        id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
        from_page_id BIGINT UNSIGNED NOT NULL,
        raw_target TEXT NOT NULL,
        target_book_slug TEXT,
        target_page_name TEXT NOT NULL,
        target_heading TEXT,
        alias TEXT,
        resolved_entity_id BIGINT UNSIGNED NULL,
        resolved_entity_type VARCHAR(10),
        state VARCHAR(24) NOT NULL CHECK (state IN ('resolved','ambiguous','unresolved','deleted')),
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        KEY `__P__oxshelf_wikilink_source_idx` (from_page_id),
        KEY `__P__oxshelf_wikilink_target_idx` (resolved_entity_id, resolved_entity_type),
        KEY `__P__oxshelf_wikilink_state_idx` (state),
        CONSTRAINT `__P__oxshelf_wikilink_source_fk` FOREIGN KEY (from_page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE
    )",
];

const REVISION_DOC_DDL: &[&str] = &[
    "`__P__oxshelf_revision_docs` (
        revision_id INT UNSIGNED PRIMARY KEY,
        doc LONGTEXT NULL,
        doc_schema_version INT UNSIGNED NULL,
        draft_generation BIGINT UNSIGNED NOT NULL DEFAULT 0,
        base_revision_count INT UNSIGNED NULL,
        known_stale TINYINT(1) NOT NULL DEFAULT 0,
        conversion_warnings TEXT NULL,
        created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        CONSTRAINT `__P__oxshelf_revision_doc_fk` FOREIGN KEY (revision_id)
            REFERENCES `__P__page_revisions` (id) ON DELETE CASCADE
    )",
    "`__P__oxshelf_draft_generations` (
        page_id BIGINT UNSIGNED NOT NULL,
        user_id INT UNSIGNED NOT NULL,
        draft_generation BIGINT UNSIGNED NOT NULL DEFAULT 0,
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        PRIMARY KEY (page_id, user_id),
        CONSTRAINT `__P__oxshelf_draft_gen_page_fk` FOREIGN KEY (page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE
    )",
];

const PAGE_EMBEDDINGS_DDL: &[&str] = &["`__P__oxshelf_page_embeddings` (
        page_id BIGINT UNSIGNED NOT NULL,
        chunk_index INT UNSIGNED NOT NULL,
        content_revision INT UNSIGNED NOT NULL,
        model VARCHAR(128) NOT NULL,
        dimensions INT UNSIGNED NOT NULL,
        heading_id VARCHAR(191) NOT NULL DEFAULT '',
        heading_text VARCHAR(255) NOT NULL DEFAULT '',
        chunk_excerpt VARCHAR(400) NOT NULL DEFAULT '',
        content_hash VARCHAR(64) NOT NULL,
        vector_f32 MEDIUMBLOB NOT NULL,
        vector_norm DOUBLE NOT NULL,
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        PRIMARY KEY (page_id, chunk_index),
        KEY `__P__oxshelf_page_embeddings_model_idx` (model, dimensions, page_id),
        CONSTRAINT `__P__oxshelf_page_embeddings_page_fk` FOREIGN KEY (page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE
    )"];

const WEBHOOK_SIGNING_DIGESTS_DDL: &[&str] = &[
    "`__P__oxshelf_webhook_secrets` (
        webhook_id INT UNSIGNED PRIMARY KEY,
        secret_ciphertext TEXT NULL,
        previous_secret_ciphertext TEXT NULL,
        rotation_expires_at TIMESTAMP(6) NULL,
        store_response_excerpt TINYINT(1) NOT NULL DEFAULT 0,
        max_attempts SMALLINT UNSIGNED NOT NULL DEFAULT 5,
        created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        CONSTRAINT `__P__oxshelf_wh_secret_fk` FOREIGN KEY (webhook_id)
            REFERENCES `__P__webhooks` (id) ON DELETE CASCADE
    )",
    "`__P__oxshelf_webhook_deliveries` (
        id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
        webhook_id INT UNSIGNED NOT NULL,
        delivery_id VARCHAR(64) NOT NULL,
        event VARCHAR(100) NOT NULL,
        attempt SMALLINT UNSIGNED NOT NULL,
        status VARCHAR(24) NOT NULL CHECK (status IN ('succeeded','retrying','failed')),
        http_status SMALLINT UNSIGNED NULL,
        duration_ms INT UNSIGNED NOT NULL DEFAULT 0,
        error_summary VARCHAR(500) NOT NULL DEFAULT '',
        response_excerpt VARCHAR(512) NULL,
        next_retry_at TIMESTAMP(6) NULL,
        created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        UNIQUE KEY `__P__oxshelf_wh_deliv_dedup_uq` (webhook_id, delivery_id, attempt),
        KEY `__P__oxshelf_wh_deliv_hook_idx` (webhook_id, created_at, id),
        CONSTRAINT `__P__oxshelf_wh_deliv_fk` FOREIGN KEY (webhook_id)
            REFERENCES `__P__webhooks` (id) ON DELETE CASCADE
    )",
    "`__P__oxshelf_watch_digest_events` (
        id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY,
        recipient_user_id INT UNSIGNED NOT NULL,
        initiator_user_id INT UNSIGNED NOT NULL,
        kind VARCHAR(32) NOT NULL CHECK (kind IN ('page_creation','page_update','comment_creation','comment_mention')),
        page_id BIGINT UNSIGNED NOT NULL,
        comment_id INT UNSIGNED NULL,
        cadence VARCHAR(16) NOT NULL CHECK (cadence IN ('hourly','daily')),
        created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        claimed_at TIMESTAMP(6) NULL,
        sent_at TIMESTAMP(6) NULL,
        KEY `__P__oxshelf_digest_pending_idx` (recipient_user_id, cadence, sent_at, id),
        KEY `__P__oxshelf_digest_sent_idx` (sent_at, created_at),
        CONSTRAINT `__P__oxshelf_digest_user_fk` FOREIGN KEY (recipient_user_id)
            REFERENCES `__P__users` (id) ON DELETE CASCADE,
        CONSTRAINT `__P__oxshelf_digest_page_fk` FOREIGN KEY (page_id)
            REFERENCES `__P__entity_page_data` (page_id) ON DELETE CASCADE
    )",
];

// The identity key takes at most 264 bytes (eight for the mirror ID and 256
// for the hash under utf8mb4). The full identity stays in an unindexed column.
const MARKDOWN_MIRRORS_DDL: &[&str] = &[
    "`__P__oxshelf_mirrors` (
        id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
        book_id BIGINT UNSIGNED NOT NULL,
        id_key VARCHAR(191) NOT NULL,
        created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        PRIMARY KEY (id),
        UNIQUE KEY oxshelf_mirrors_book_uq (book_id)
    )",
    "`__P__oxshelf_mirror_entries` (
        mirror_id BIGINT UNSIGNED NOT NULL,
        identity_hash VARCHAR(64) NOT NULL CHECK (identity_hash REGEXP '^[0-9a-f]{64}$'),
        identity TEXT NOT NULL,
        entity_type VARCHAR(16) NOT NULL CHECK (entity_type IN ('page','chapter')),
        entity_id BIGINT UNSIGNED NOT NULL,
        source_path TEXT NOT NULL,
        source_url TEXT NULL,
        source_hash VARCHAR(64) COLLATE utf8mb4_bin NULL CHECK (source_hash IS NULL OR (CHAR_LENGTH(source_hash) = 64 AND source_hash NOT REGEXP '[^0-9a-f]')),
        created_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        updated_at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
        PRIMARY KEY (mirror_id, identity_hash),
        UNIQUE KEY oxshelf_mirror_ent_entity_uq (entity_type, entity_id),
        KEY oxshelf_mirror_ent_mirror_idx (mirror_id),
        CONSTRAINT `__P__oxshelf_mirror_entries_fk` FOREIGN KEY (mirror_id)
            REFERENCES `__P__oxshelf_mirrors` (id) ON DELETE CASCADE
    )",
];
