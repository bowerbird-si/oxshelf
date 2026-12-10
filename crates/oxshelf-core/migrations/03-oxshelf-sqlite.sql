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
