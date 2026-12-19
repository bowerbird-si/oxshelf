-- OxShelf additive DDL. Each boundary ends one atomic migration batch.
CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_oauth_clients" (
  id TEXT COLLATE BINARY NOT NULL PRIMARY KEY CHECK (length(id) <= 26),
  client_id TEXT COLLATE BINARY NOT NULL CHECK (length(client_id) <= 512),
  registration TEXT COLLATE BINARY NOT NULL CHECK (length(registration) <= 8),
  name TEXT COLLATE BINARY CHECK (length(name) <= 120),
  client_uri TEXT COLLATE BINARY CHECK (length(client_uri) <= 512),
  logo_uri TEXT COLLATE BINARY CHECK (length(logo_uri) <= 512),
  redirect_uris TEXT NOT NULL CHECK (json_valid(redirect_uris)),
  family TEXT COLLATE BINARY NOT NULL CHECK (length(family) <= 32),
  metadata_fetched_at TEXT NULL,
  last_used_at TEXT NULL,
  created_at TEXT NULL,
  updated_at TEXT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__mcp_client_id_unique" ON "__PREFIX__mcp_oauth_clients" (client_id);

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_grants" (
  id TEXT COLLATE BINARY NOT NULL PRIMARY KEY CHECK (length(id) <= 26),
  mcp_oauth_client_id TEXT COLLATE BINARY NOT NULL CHECK (length(mcp_oauth_client_id) <= 26),
  user_id INTEGER NOT NULL CHECK (user_id BETWEEN 0 AND 4294967295),
  scopes TEXT NOT NULL CHECK (json_valid(scopes)),
  family TEXT COLLATE BINARY NOT NULL CHECK (length(family) <= 32),
  last_used_at TEXT NULL,
  revoked_at TEXT NULL,
  created_at TEXT NULL,
  updated_at TEXT NULL,
  CONSTRAINT "__PREFIX__mcp_grant_client_fk" FOREIGN KEY (mcp_oauth_client_id)
    REFERENCES "__PREFIX__mcp_oauth_clients" (id) ON DELETE CASCADE,
  CONSTRAINT "__PREFIX__mcp_grant_user_fk" FOREIGN KEY (user_id)
    REFERENCES "__PREFIX__users" (id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__mcp_grant_user_revoked_idx" ON "__PREFIX__mcp_grants" (user_id, revoked_at);

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_authorization_requests" (
  id TEXT COLLATE BINARY NOT NULL PRIMARY KEY CHECK (length(id) <= 26),
  mcp_oauth_client_id TEXT COLLATE BINARY NOT NULL CHECK (length(mcp_oauth_client_id) <= 26),
  redirect_uri TEXT COLLATE BINARY NOT NULL,
  state TEXT COLLATE BINARY,
  code_challenge TEXT COLLATE BINARY NOT NULL CHECK (length(code_challenge) <= 128),
  scopes TEXT NOT NULL CHECK (json_valid(scopes)),
  resource TEXT COLLATE BINARY CHECK (length(resource) <= 512),
  expires_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  created_at TEXT NULL,
  updated_at TEXT NULL,
  CONSTRAINT "__PREFIX__mcp_request_client_fk" FOREIGN KEY (mcp_oauth_client_id)
    REFERENCES "__PREFIX__mcp_oauth_clients" (id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__mcp_request_expiry_idx" ON "__PREFIX__mcp_authorization_requests" (expires_at);

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_authorization_codes" (
  id INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" >= 0),
  code_hash TEXT COLLATE BINARY NOT NULL CHECK (length(code_hash) <= 64),
  mcp_grant_id TEXT COLLATE BINARY NOT NULL CHECK (length(mcp_grant_id) <= 26),
  redirect_uri TEXT COLLATE BINARY NOT NULL,
  code_challenge TEXT COLLATE BINARY NOT NULL CHECK (length(code_challenge) <= 128),
  resource TEXT COLLATE BINARY CHECK (length(resource) <= 512),
  scopes TEXT NOT NULL CHECK (json_valid(scopes)),
  expires_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  used_at TEXT NULL,
  created_at TEXT NULL,
  updated_at TEXT NULL,
  CONSTRAINT "__PREFIX__mcp_code_grant_fk" FOREIGN KEY (mcp_grant_id)
    REFERENCES "__PREFIX__mcp_grants" (id) ON DELETE CASCADE
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__mcp_code_hash_unique" ON "__PREFIX__mcp_authorization_codes" (code_hash);
CREATE INDEX IF NOT EXISTS "__PREFIX__mcp_code_expiry_idx" ON "__PREFIX__mcp_authorization_codes" (expires_at);

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_tokens" (
  id INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" >= 0),
  mcp_grant_id TEXT COLLATE BINARY NOT NULL CHECK (length(mcp_grant_id) <= 26),
  mcp_authorization_code_id INTEGER CHECK (mcp_authorization_code_id >= 0),
  access_hash TEXT COLLATE BINARY NOT NULL CHECK (length(access_hash) <= 64),
  access_expires_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  refresh_hash TEXT COLLATE BINARY CHECK (length(refresh_hash) <= 64),
  refresh_expires_at TEXT NULL,
  replaced_by_id INTEGER CHECK (replaced_by_id >= 0),
  rotated_at TEXT NULL,
  revoked_at TEXT NULL,
  created_at TEXT NULL,
  updated_at TEXT NULL,
  CONSTRAINT "__PREFIX__mcp_token_grant_fk" FOREIGN KEY (mcp_grant_id)
    REFERENCES "__PREFIX__mcp_grants" (id) ON DELETE CASCADE,
  CONSTRAINT "__PREFIX__mcp_token_code_fk" FOREIGN KEY (mcp_authorization_code_id)
    REFERENCES "__PREFIX__mcp_authorization_codes" (id) ON DELETE SET NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__mcp_token_access_unique" ON "__PREFIX__mcp_tokens" (access_hash);
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__mcp_token_refresh_unique" ON "__PREFIX__mcp_tokens" (refresh_hash);
CREATE INDEX IF NOT EXISTS "__PREFIX__mcp_token_expiry_idx" ON "__PREFIX__mcp_tokens" (refresh_expires_at);

-- batch

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_revision_attributions" (
  revision_id INTEGER PRIMARY KEY CHECK (revision_id BETWEEN 0 AND 4294967295),
  grant_id TEXT COLLATE BINARY CHECK (length(grant_id) <= 26),
  client_id TEXT COLLATE BINARY NOT NULL CHECK (length(client_id) <= 512),
  client_name TEXT COLLATE BINARY NOT NULL CHECK (length(client_name) <= 120),
  client_host TEXT COLLATE BINARY NOT NULL DEFAULT '' CHECK (length(client_host) <= 255),
  client_family TEXT COLLATE BINARY NOT NULL CHECK (length(client_family) <= 32),
  client_verdict TEXT COLLATE BINARY NOT NULL CHECK (length(client_verdict) <= 24),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CONSTRAINT "__PREFIX__mcp_revision_attribution_fk" FOREIGN KEY (revision_id)
    REFERENCES "__PREFIX__page_revisions" (id) ON DELETE CASCADE,
  CONSTRAINT "__PREFIX__mcp_revision_grant_fk" FOREIGN KEY (grant_id)
    REFERENCES "__PREFIX__mcp_grants" (id) ON DELETE SET NULL
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_activity_attributions" (
  activity_id INTEGER PRIMARY KEY CHECK (activity_id BETWEEN 0 AND 4294967295),
  grant_id TEXT COLLATE BINARY CHECK (length(grant_id) <= 26),
  client_id TEXT COLLATE BINARY NOT NULL CHECK (length(client_id) <= 512),
  client_name TEXT COLLATE BINARY NOT NULL CHECK (length(client_name) <= 120),
  client_host TEXT COLLATE BINARY NOT NULL DEFAULT '' CHECK (length(client_host) <= 255),
  client_family TEXT COLLATE BINARY NOT NULL CHECK (length(client_family) <= 32),
  client_verdict TEXT COLLATE BINARY NOT NULL CHECK (length(client_verdict) <= 24),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CONSTRAINT "__PREFIX__mcp_activity_attribution_fk" FOREIGN KEY (activity_id)
    REFERENCES "__PREFIX__activities" (id) ON DELETE CASCADE,
  CONSTRAINT "__PREFIX__mcp_activity_grant_fk" FOREIGN KEY (grant_id)
    REFERENCES "__PREFIX__mcp_grants" (id) ON DELETE SET NULL
) STRICT;

-- batch

CREATE TABLE IF NOT EXISTS "__PREFIX__mcp_grant_identities" (
  grant_id TEXT COLLATE BINARY NOT NULL PRIMARY KEY CHECK (length(grant_id) <= 26),
  client_name TEXT COLLATE BINARY NOT NULL CHECK (length(client_name) <= 120),
  client_host TEXT COLLATE BINARY NOT NULL DEFAULT '' CHECK (length(client_host) <= 255),
  client_verdict TEXT COLLATE BINARY NOT NULL CHECK (length(client_verdict) <= 24),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CONSTRAINT "__PREFIX__mcp_gid_fk" FOREIGN KEY (grant_id)
    REFERENCES "__PREFIX__mcp_grants" (id) ON DELETE CASCADE
) STRICT;

-- batch

ALTER TABLE "__PREFIX__mcp_tokens" ADD COLUMN scopes TEXT CHECK (scopes IS NULL OR json_valid(scopes));


-- batch
CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_page_extensions" (
    page_id INTEGER PRIMARY KEY,
    parent_page_id INTEGER,
    workflow_status TEXT COLLATE BINARY CHECK (workflow_status IN ('verified','in_review','outdated','draft')),
    frontmatter TEXT,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "__PREFIX__oxshelf_page_ext_page_fk" FOREIGN KEY (page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE,
    CONSTRAINT "__PREFIX__oxshelf_page_ext_parent_fk" FOREIGN KEY (parent_page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE SET NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_page_ext_parent_idx" ON "__PREFIX__oxshelf_page_extensions" (parent_page_id);
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_page_ext_status_idx" ON "__PREFIX__oxshelf_page_extensions" (workflow_status);

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_page_ancestors" (
    ancestor_page_id INTEGER NOT NULL,
    descendant_page_id INTEGER NOT NULL,
    depth INTEGER NOT NULL CHECK (depth BETWEEN 1 AND 16),
    PRIMARY KEY (ancestor_page_id, descendant_page_id),
    CONSTRAINT "__PREFIX__oxshelf_ancestor_page_fk" FOREIGN KEY (ancestor_page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE,
    CONSTRAINT "__PREFIX__oxshelf_descendant_page_fk" FOREIGN KEY (descendant_page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_ancestor_depth_idx" ON "__PREFIX__oxshelf_page_ancestors" (descendant_page_id, depth);

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_wikilinks" (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_page_id INTEGER NOT NULL,
    raw_target TEXT COLLATE BINARY NOT NULL,
    target_book_slug TEXT COLLATE BINARY,
    target_page_name TEXT COLLATE BINARY NOT NULL,
    target_heading TEXT COLLATE BINARY,
    alias TEXT,
    resolved_entity_id INTEGER,
    resolved_entity_type TEXT COLLATE BINARY,
    state TEXT COLLATE BINARY NOT NULL CHECK (state IN ('resolved','ambiguous','unresolved','deleted')),
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "__PREFIX__oxshelf_wikilink_source_fk" FOREIGN KEY (from_page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_wikilink_source_idx" ON "__PREFIX__oxshelf_wikilinks" (from_page_id);
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_wikilink_target_idx" ON "__PREFIX__oxshelf_wikilinks" (resolved_entity_id, resolved_entity_type);
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_wikilink_state_idx" ON "__PREFIX__oxshelf_wikilinks" (state);

-- batch
ALTER TABLE "__PREFIX__oxshelf_page_extensions" ADD COLUMN status_updated_at TEXT;
ALTER TABLE "__PREFIX__oxshelf_page_extensions" ADD COLUMN status_updated_by INTEGER;

-- batch
ALTER TABLE "__PREFIX__oxshelf_page_extensions" ADD COLUMN doc TEXT;
ALTER TABLE "__PREFIX__oxshelf_page_extensions" ADD COLUMN doc_schema_version INTEGER;
ALTER TABLE "__PREFIX__oxshelf_page_extensions" ADD COLUMN doc_source_hash TEXT COLLATE BINARY;
ALTER TABLE "__PREFIX__oxshelf_page_extensions" ADD COLUMN draft_generation INTEGER NOT NULL DEFAULT 0 CHECK (draft_generation >= 0);

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_revision_docs" (
    revision_id INTEGER NOT NULL,
    doc TEXT,
    doc_schema_version INTEGER,
    draft_generation INTEGER NOT NULL DEFAULT 0 CHECK (draft_generation >= 0),
    base_revision_count INTEGER CHECK (base_revision_count IS NULL OR base_revision_count >= 0),
    known_stale INTEGER NOT NULL DEFAULT 0 CHECK (known_stale IN (0, 1)),
    conversion_warnings TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (revision_id),
    CONSTRAINT "__PREFIX__oxshelf_revision_doc_fk" FOREIGN KEY (revision_id)
        REFERENCES "__PREFIX__page_revisions" (id) ON DELETE CASCADE
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_draft_generations" (
    page_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    draft_generation INTEGER NOT NULL DEFAULT 0 CHECK (draft_generation >= 0),
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (page_id, user_id),
    CONSTRAINT "__PREFIX__oxshelf_draft_gen_page_fk" FOREIGN KEY (page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE
) STRICT;

-- batch
CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_page_embeddings" (
    page_id INTEGER NOT NULL,
    chunk_index INTEGER NOT NULL CHECK (chunk_index >= 0),
    content_revision INTEGER NOT NULL CHECK (content_revision >= 0),
    model TEXT COLLATE BINARY NOT NULL,
    dimensions INTEGER NOT NULL CHECK (dimensions > 0),
    heading_id TEXT COLLATE BINARY NOT NULL DEFAULT '',
    heading_text TEXT NOT NULL DEFAULT '',
    chunk_excerpt TEXT NOT NULL DEFAULT '',
    content_hash TEXT COLLATE BINARY NOT NULL,
    vector_f32 BLOB NOT NULL,
    vector_norm REAL NOT NULL,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (page_id, chunk_index),
    CONSTRAINT "__PREFIX__oxshelf_page_embeddings_page_fk" FOREIGN KEY (page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_page_embeddings_model_idx" ON "__PREFIX__oxshelf_page_embeddings" (model, dimensions, page_id);

-- batch
CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_webhook_secrets" (
    webhook_id INTEGER PRIMARY KEY,
    secret_ciphertext TEXT,
    previous_secret_ciphertext TEXT,
    rotation_expires_at TEXT,
    store_response_excerpt INTEGER NOT NULL DEFAULT 0 CHECK (store_response_excerpt IN (0, 1)),
    max_attempts INTEGER NOT NULL DEFAULT 5 CHECK (max_attempts BETWEEN 1 AND 10),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "__PREFIX__oxshelf_wh_secret_fk" FOREIGN KEY (webhook_id)
        REFERENCES "__PREFIX__webhooks" (id) ON DELETE CASCADE
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_webhook_deliveries" (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    webhook_id INTEGER NOT NULL,
    delivery_id TEXT COLLATE BINARY NOT NULL,
    event TEXT COLLATE BINARY NOT NULL,
    attempt INTEGER NOT NULL CHECK (attempt >= 1),
    status TEXT COLLATE BINARY NOT NULL CHECK (status IN ('succeeded','retrying','failed')),
    http_status INTEGER,
    duration_ms INTEGER NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
    error_summary TEXT NOT NULL DEFAULT '',
    response_excerpt TEXT,
    next_retry_at TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT "__PREFIX__oxshelf_wh_deliv_fk" FOREIGN KEY (webhook_id)
        REFERENCES "__PREFIX__webhooks" (id) ON DELETE CASCADE
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__oxshelf_wh_deliv_dedup_uq" ON "__PREFIX__oxshelf_webhook_deliveries" (webhook_id, delivery_id, attempt);
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_wh_deliv_hook_idx" ON "__PREFIX__oxshelf_webhook_deliveries" (webhook_id, created_at, id);

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_watch_digest_events" (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    recipient_user_id INTEGER NOT NULL,
    initiator_user_id INTEGER NOT NULL,
    kind TEXT COLLATE BINARY NOT NULL CHECK (kind IN ('page_creation','page_update','comment_creation','comment_mention')),
    page_id INTEGER NOT NULL,
    comment_id INTEGER,
    cadence TEXT COLLATE BINARY NOT NULL CHECK (cadence IN ('hourly','daily')),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    claimed_at TEXT,
    sent_at TEXT,
    CONSTRAINT "__PREFIX__oxshelf_digest_user_fk" FOREIGN KEY (recipient_user_id)
        REFERENCES "__PREFIX__users" (id) ON DELETE CASCADE,
    CONSTRAINT "__PREFIX__oxshelf_digest_page_fk" FOREIGN KEY (page_id)
        REFERENCES "__PREFIX__entity_page_data" (page_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_digest_pending_idx" ON "__PREFIX__oxshelf_watch_digest_events" (recipient_user_id, cadence, sent_at, id);
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_digest_sent_idx" ON "__PREFIX__oxshelf_watch_digest_events" (sent_at, created_at);

-- batch
CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_mirrors" (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    book_id INTEGER NOT NULL,
    id_key TEXT COLLATE BINARY NOT NULL CHECK (length(id_key) <= 191),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__oxshelf_mirrors_book_uq" ON "__PREFIX__oxshelf_mirrors" (book_id);

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_mirror_entries" (
    mirror_id INTEGER NOT NULL,
    identity_hash TEXT COLLATE BINARY NOT NULL CHECK (length(identity_hash) = 64 AND length(CAST(identity_hash AS BLOB)) = 64
        AND identity_hash NOT GLOB '*[^0-9a-f]*'),
    identity TEXT NOT NULL,
    entity_type TEXT COLLATE BINARY NOT NULL CHECK (entity_type IN ('page','chapter')),
    entity_id INTEGER NOT NULL,
    source_path TEXT NOT NULL,
    source_url TEXT,
    source_hash TEXT COLLATE BINARY CHECK (source_hash IS NULL OR (length(source_hash) = 64 AND length(CAST(source_hash AS BLOB)) = 64
        AND source_hash NOT GLOB '*[^0-9a-f]*')),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (mirror_id, identity_hash),
    CONSTRAINT "__PREFIX__oxshelf_mirror_entries_fk" FOREIGN KEY (mirror_id)
        REFERENCES "__PREFIX__oxshelf_mirrors" (id) ON DELETE CASCADE
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__oxshelf_mirror_ent_entity_uq" ON "__PREFIX__oxshelf_mirror_entries" (entity_type, entity_id);
CREATE INDEX IF NOT EXISTS "__PREFIX__oxshelf_mirror_ent_mirror_idx" ON "__PREFIX__oxshelf_mirror_entries" (mirror_id);
