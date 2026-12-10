-- Source: BookStack v26.09.3 (bf680915b6dbaf93eee5234ec72dc33bc5abafbf), MIT. See NOTICE.
-- Native SQLite translation. __PREFIX__ is a validated literal namespace.
-- SQLite requires an explicit ID for entities because its primary key is composite.
-- NOCASE is SQLite ASCII case folding, not a BookStack Unicode search oracle.
-- Unsigned BIGINT values are supported only up to the native signed 64-bit limit.
-- Allocate one in the same write transaction with DbTx::allocate_sqlite_entity_id.

CREATE TABLE IF NOT EXISTS "__PREFIX__activities" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "type" TEXT NOT NULL CHECK (length("type") <= 191),
  "detail" TEXT NOT NULL,
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "ip" TEXT NOT NULL CHECK (length("ip") <= 45),
  "loggable_id" INTEGER DEFAULT NULL CHECK ("loggable_id" >= 0),
  "loggable_type" TEXT DEFAULT NULL CHECK (length("loggable_type") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__activities_user_id_index" ON "__PREFIX__activities" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__activities_entity_id_index" ON "__PREFIX__activities" ("loggable_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__activities_key_index" ON "__PREFIX__activities" ("type");
CREATE INDEX IF NOT EXISTS "__PREFIX__activities_created_at_index" ON "__PREFIX__activities" ("created_at");
CREATE INDEX IF NOT EXISTS "__PREFIX__activities_ip_index" ON "__PREFIX__activities" ("ip");

CREATE TABLE IF NOT EXISTS "__PREFIX__api_tokens" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "token_id" TEXT COLLATE BINARY NOT NULL CHECK (length("token_id") <= 191),
  "secret" TEXT COLLATE BINARY NOT NULL CHECK (length("secret") <= 191),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN 0 AND 4294967295),
  "expires_at" TEXT NOT NULL,
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__api_tokens_token_id_unique" ON "__PREFIX__api_tokens" ("token_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__api_tokens_user_id_index" ON "__PREFIX__api_tokens" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__api_tokens_expires_at_index" ON "__PREFIX__api_tokens" ("expires_at");

CREATE TABLE IF NOT EXISTS "__PREFIX__attachments" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "path" TEXT COLLATE BINARY NOT NULL,
  "extension" TEXT NOT NULL CHECK (length("extension") <= 20),
  "uploaded_to" INTEGER NOT NULL CHECK ("uploaded_to" >= 0),
  "external" INTEGER NOT NULL CHECK ("external" IN (0, 1)),
  "order" INTEGER NOT NULL CHECK ("order" BETWEEN -2147483648 AND 2147483647),
  "created_by" INTEGER DEFAULT NULL CHECK ("created_by" BETWEEN 0 AND 4294967295),
  "updated_by" INTEGER DEFAULT NULL CHECK ("updated_by" BETWEEN 0 AND 4294967295),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__attachments_uploaded_to_index" ON "__PREFIX__attachments" ("uploaded_to");

CREATE TABLE IF NOT EXISTS "__PREFIX__bookshelves_books" (
  "bookshelf_id" INTEGER NOT NULL CHECK ("bookshelf_id" >= 0),
  "book_id" INTEGER NOT NULL CHECK ("book_id" >= 0),
  "order" INTEGER NOT NULL CHECK ("order" BETWEEN 0 AND 4294967295),
  PRIMARY KEY ("bookshelf_id","book_id")
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__bookshelves_books_book_id_foreign" ON "__PREFIX__bookshelves_books" ("book_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__cache" (
  "key" TEXT COLLATE BINARY NOT NULL CHECK (length("key") <= 191),
  "value" TEXT NOT NULL,
  "expiration" INTEGER NOT NULL CHECK ("expiration" BETWEEN -2147483648 AND 2147483647)
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__cache_key_unique" ON "__PREFIX__cache" ("key");

CREATE TABLE IF NOT EXISTS "__PREFIX__comments" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "commentable_id" INTEGER NOT NULL CHECK ("commentable_id" >= 0),
  "commentable_type" TEXT NOT NULL CHECK (length("commentable_type") <= 191),
  "html" TEXT DEFAULT NULL,
  "parent_id" INTEGER DEFAULT NULL CHECK ("parent_id" BETWEEN 0 AND 4294967295),
  "local_id" INTEGER DEFAULT NULL CHECK ("local_id" BETWEEN 0 AND 4294967295),
  "created_by" INTEGER DEFAULT NULL CHECK ("created_by" BETWEEN 0 AND 4294967295),
  "updated_by" INTEGER DEFAULT NULL CHECK ("updated_by" BETWEEN 0 AND 4294967295),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "content_ref" TEXT NOT NULL CHECK (length("content_ref") <= 191),
  "archived" INTEGER NOT NULL CHECK ("archived" IN (0, 1))
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__comments_entity_id_entity__e7dc8b71" ON "__PREFIX__comments" ("commentable_id","commentable_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__comments_local_id_index" ON "__PREFIX__comments" ("local_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__comments_archived_index" ON "__PREFIX__comments" ("archived");

CREATE TABLE IF NOT EXISTS "__PREFIX__deletions" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "deleted_by" INTEGER DEFAULT NULL CHECK ("deleted_by" BETWEEN 0 AND 4294967295),
  "deletable_type" TEXT NOT NULL CHECK (length("deletable_type") <= 100),
  "deletable_id" INTEGER NOT NULL CHECK ("deletable_id" >= 0),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__deletions_deleted_by_index" ON "__PREFIX__deletions" ("deleted_by");
CREATE INDEX IF NOT EXISTS "__PREFIX__deletions_deletable_type_index" ON "__PREFIX__deletions" ("deletable_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__deletions_deletable_id_index" ON "__PREFIX__deletions" ("deletable_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__email_confirmations" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "token" TEXT COLLATE BINARY NOT NULL CHECK (length("token") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__email_confirmations_user_id_index" ON "__PREFIX__email_confirmations" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__email_confirmations_token_index" ON "__PREFIX__email_confirmations" ("token");

CREATE TABLE IF NOT EXISTS "__PREFIX__entities" (
  "id" INTEGER NOT NULL CHECK ("id" >= 0),
  "type" TEXT NOT NULL CHECK (length("type") <= 10),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "slug" TEXT COLLATE NOCASE NOT NULL CHECK (length("slug") <= 191),
  "book_id" INTEGER DEFAULT NULL CHECK ("book_id" >= 0),
  "chapter_id" INTEGER DEFAULT NULL CHECK ("chapter_id" >= 0),
  "priority" INTEGER DEFAULT NULL CHECK ("priority" BETWEEN 0 AND 4294967295),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "deleted_at" TEXT DEFAULT NULL,
  "created_by" INTEGER DEFAULT NULL CHECK ("created_by" BETWEEN 0 AND 4294967295),
  "updated_by" INTEGER DEFAULT NULL CHECK ("updated_by" BETWEEN 0 AND 4294967295),
  "owned_by" INTEGER DEFAULT NULL CHECK ("owned_by" BETWEEN 0 AND 4294967295),
  PRIMARY KEY ("id","type")
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_type_index" ON "__PREFIX__entities" ("type");
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_slug_index" ON "__PREFIX__entities" ("slug");
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_book_id_index" ON "__PREFIX__entities" ("book_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_chapter_id_index" ON "__PREFIX__entities" ("chapter_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_updated_at_index" ON "__PREFIX__entities" ("updated_at");
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_deleted_at_index" ON "__PREFIX__entities" ("deleted_at");
CREATE INDEX IF NOT EXISTS "__PREFIX__entities_owned_by_index" ON "__PREFIX__entities" ("owned_by");

CREATE TABLE IF NOT EXISTS "__PREFIX__entity_container_data" (
  "entity_id" INTEGER NOT NULL CHECK ("entity_id" >= 0),
  "entity_type" TEXT NOT NULL CHECK (length("entity_type") <= 10),
  "description" TEXT NOT NULL,
  "description_html" TEXT NOT NULL,
  "default_template_id" INTEGER DEFAULT NULL CHECK ("default_template_id" >= 0),
  "image_id" INTEGER DEFAULT NULL CHECK ("image_id" BETWEEN 0 AND 4294967295),
  "sort_rule_id" INTEGER DEFAULT NULL CHECK ("sort_rule_id" BETWEEN 0 AND 4294967295),
  PRIMARY KEY ("entity_id","entity_type")
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__entity_page_data" (
  "page_id" INTEGER NOT NULL CHECK ("page_id" >= 0),
  "draft" INTEGER NOT NULL CHECK ("draft" IN (0, 1)),
  "template" INTEGER NOT NULL CHECK ("template" IN (0, 1)),
  "revision_count" INTEGER NOT NULL CHECK ("revision_count" BETWEEN 0 AND 4294967295),
  "editor" TEXT NOT NULL CHECK (length("editor") <= 50),
  "html" TEXT NOT NULL,
  "text" TEXT NOT NULL,
  "markdown" TEXT NOT NULL,
  PRIMARY KEY ("page_id")
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__entity_page_data_draft_index" ON "__PREFIX__entity_page_data" ("draft");
CREATE INDEX IF NOT EXISTS "__PREFIX__entity_page_data_template_index" ON "__PREFIX__entity_page_data" ("template");

CREATE TABLE IF NOT EXISTS "__PREFIX__entity_permissions" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" >= 0),
  "entity_id" INTEGER NOT NULL CHECK ("entity_id" >= 0),
  "entity_type" TEXT NOT NULL CHECK (length("entity_type") <= 25),
  "role_id" INTEGER NOT NULL CHECK ("role_id" BETWEEN 0 AND 4294967295),
  "view" INTEGER NOT NULL DEFAULT 0 CHECK ("view" IN (0, 1)),
  "create" INTEGER NOT NULL DEFAULT 0 CHECK ("create" IN (0, 1)),
  "update" INTEGER NOT NULL DEFAULT 0 CHECK ("update" IN (0, 1)),
  "delete" INTEGER NOT NULL DEFAULT 0 CHECK ("delete" IN (0, 1))
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__new_entity_permissions_ent_c95fad5c" ON "__PREFIX__entity_permissions" ("entity_id","entity_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__new_entity_permissions_rol_38fae46d" ON "__PREFIX__entity_permissions" ("role_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__failed_jobs" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" >= 0),
  "uuid" TEXT COLLATE BINARY NOT NULL CHECK (length("uuid") <= 191),
  "connection" TEXT NOT NULL,
  "queue" TEXT NOT NULL,
  "payload" TEXT NOT NULL,
  "exception" TEXT NOT NULL,
  "failed_at" TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__failed_jobs_uuid_unique" ON "__PREFIX__failed_jobs" ("uuid");

CREATE TABLE IF NOT EXISTS "__PREFIX__favourites" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "favouritable_id" INTEGER NOT NULL CHECK ("favouritable_id" >= 0),
  "favouritable_type" TEXT NOT NULL CHECK (length("favouritable_type") <= 100),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__favouritable_index" ON "__PREFIX__favourites" ("favouritable_id","favouritable_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__favourites_user_id_index" ON "__PREFIX__favourites" ("user_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__images" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "url" TEXT COLLATE BINARY NOT NULL CHECK (length("url") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "created_by" INTEGER DEFAULT NULL CHECK ("created_by" BETWEEN 0 AND 4294967295),
  "updated_by" INTEGER DEFAULT NULL CHECK ("updated_by" BETWEEN 0 AND 4294967295),
  "path" TEXT COLLATE BINARY NOT NULL CHECK (length("path") <= 400),
  "type" TEXT NOT NULL CHECK (length("type") <= 191),
  "uploaded_to" INTEGER DEFAULT NULL CHECK ("uploaded_to" >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__images_type_index" ON "__PREFIX__images" ("type");
CREATE INDEX IF NOT EXISTS "__PREFIX__images_uploaded_to_index" ON "__PREFIX__images" ("uploaded_to");

CREATE TABLE IF NOT EXISTS "__PREFIX__imports" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "path" TEXT COLLATE BINARY NOT NULL CHECK (length("path") <= 191),
  "size" INTEGER NOT NULL CHECK ("size" BETWEEN -2147483648 AND 2147483647),
  "type" TEXT NOT NULL CHECK (length("type") <= 191),
  "metadata" TEXT NOT NULL,
  "created_by" INTEGER DEFAULT NULL CHECK ("created_by" BETWEEN 0 AND 4294967295),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__imports_created_by_index" ON "__PREFIX__imports" ("created_by");

CREATE TABLE IF NOT EXISTS "__PREFIX__jobs" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" >= 0),
  "queue" TEXT NOT NULL CHECK (length("queue") <= 191),
  "payload" TEXT NOT NULL,
  "attempts" INTEGER NOT NULL CHECK ("attempts" BETWEEN 0 AND 255),
  "reserved_at" INTEGER DEFAULT NULL CHECK ("reserved_at" BETWEEN 0 AND 4294967295),
  "available_at" INTEGER NOT NULL CHECK ("available_at" BETWEEN 0 AND 4294967295),
  "created_at" INTEGER NOT NULL CHECK ("created_at" BETWEEN 0 AND 4294967295)
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__jobs_queue_index" ON "__PREFIX__jobs" ("queue");

CREATE TABLE IF NOT EXISTS "__PREFIX__joint_permissions" (
  "role_id" INTEGER NOT NULL CHECK ("role_id" BETWEEN -2147483648 AND 2147483647),
  "entity_type" TEXT NOT NULL CHECK (length("entity_type") <= 191),
  "entity_id" INTEGER NOT NULL CHECK ("entity_id" >= 0),
  "status" INTEGER NOT NULL CHECK ("status" BETWEEN 0 AND 255),
  "owner_id" INTEGER DEFAULT NULL CHECK ("owner_id" BETWEEN 0 AND 4294967295),
  PRIMARY KEY ("role_id","entity_type","entity_id")
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__joint_permissions_entity_i_a13ca404" ON "__PREFIX__joint_permissions" ("entity_id","entity_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__joint_permissions_role_id_index" ON "__PREFIX__joint_permissions" ("role_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__joint_permissions_status_index" ON "__PREFIX__joint_permissions" ("status");
CREATE INDEX IF NOT EXISTS "__PREFIX__joint_permissions_owner_id_index" ON "__PREFIX__joint_permissions" ("owner_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__mention_history" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "mentionable_type" TEXT NOT NULL CHECK (length("mentionable_type") <= 50),
  "mentionable_id" INTEGER NOT NULL CHECK ("mentionable_id" >= 0),
  "from_user_id" INTEGER NOT NULL CHECK ("from_user_id" BETWEEN 0 AND 4294967295),
  "to_user_id" INTEGER NOT NULL CHECK ("to_user_id" BETWEEN 0 AND 4294967295),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__mention_history_mentionabl_47ac3f81" ON "__PREFIX__mention_history" ("mentionable_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__mention_history_mentionabl_63a2a619" ON "__PREFIX__mention_history" ("mentionable_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__mfa_values" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "method" TEXT NOT NULL CHECK (length("method") <= 20),
  "value" TEXT NOT NULL,
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__mfa_values_user_id_index" ON "__PREFIX__mfa_values" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__mfa_values_method_index" ON "__PREFIX__mfa_values" ("method");

CREATE TABLE IF NOT EXISTS "__PREFIX__migrations" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "migration" TEXT NOT NULL CHECK (length("migration") <= 191),
  "batch" INTEGER NOT NULL CHECK ("batch" BETWEEN -2147483648 AND 2147483647)
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__page_revisions" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "page_id" INTEGER NOT NULL CHECK ("page_id" >= 0),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "html" TEXT NOT NULL,
  "text" TEXT NOT NULL,
  "created_by" INTEGER DEFAULT NULL CHECK ("created_by" BETWEEN 0 AND 4294967295),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "slug" TEXT COLLATE NOCASE NOT NULL CHECK (length("slug") <= 191),
  "book_slug" TEXT COLLATE NOCASE NOT NULL CHECK (length("book_slug") <= 191),
  "type" TEXT NOT NULL DEFAULT 'version' CHECK (length("type") <= 191),
  "markdown" TEXT NOT NULL DEFAULT '',
  "summary" TEXT DEFAULT NULL CHECK (length("summary") <= 191),
  "revision_number" INTEGER NOT NULL CHECK ("revision_number" BETWEEN -2147483648 AND 2147483647)
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__page_revisions_page_id_index" ON "__PREFIX__page_revisions" ("page_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__page_revisions_slug_index" ON "__PREFIX__page_revisions" ("slug");
CREATE INDEX IF NOT EXISTS "__PREFIX__page_revisions_book_slug_index" ON "__PREFIX__page_revisions" ("book_slug");
CREATE INDEX IF NOT EXISTS "__PREFIX__page_revisions_type_index" ON "__PREFIX__page_revisions" ("type");
CREATE INDEX IF NOT EXISTS "__PREFIX__page_revisions_revision_nu_fe3c77d1" ON "__PREFIX__page_revisions" ("revision_number");

CREATE TABLE IF NOT EXISTS "__PREFIX__password_resets" (
  "email" TEXT COLLATE NOCASE NOT NULL CHECK (length("email") <= 191),
  "token" TEXT COLLATE BINARY NOT NULL CHECK (length("token") <= 191),
  "created_at" TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__password_resets_email_index" ON "__PREFIX__password_resets" ("email");
CREATE INDEX IF NOT EXISTS "__PREFIX__password_resets_token_index" ON "__PREFIX__password_resets" ("token");

CREATE TABLE IF NOT EXISTS "__PREFIX__references" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" >= 0),
  "from_id" INTEGER NOT NULL CHECK ("from_id" >= 0),
  "from_type" TEXT NOT NULL CHECK (length("from_type") <= 25),
  "to_id" INTEGER NOT NULL CHECK ("to_id" >= 0),
  "to_type" TEXT NOT NULL CHECK (length("to_type") <= 25)
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__references_from_id_index" ON "__PREFIX__references" ("from_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__references_from_type_index" ON "__PREFIX__references" ("from_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__references_to_id_index" ON "__PREFIX__references" ("to_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__references_to_type_index" ON "__PREFIX__references" ("to_type");

CREATE TABLE IF NOT EXISTS "__PREFIX__role_permissions" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__permissions_name_unique" ON "__PREFIX__role_permissions" ("name");

CREATE TABLE IF NOT EXISTS "__PREFIX__roles" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "display_name" TEXT COLLATE NOCASE DEFAULT NULL CHECK (length("display_name") <= 191),
  "description" TEXT DEFAULT NULL CHECK (length("description") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "system_name" TEXT NOT NULL CHECK (length("system_name") <= 191),
  "external_auth_id" TEXT COLLATE BINARY NOT NULL DEFAULT '' CHECK (length("external_auth_id") <= 180),
  "mfa_enforced" INTEGER NOT NULL CHECK ("mfa_enforced" IN (0, 1))
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__roles_system_name_index" ON "__PREFIX__roles" ("system_name");
CREATE INDEX IF NOT EXISTS "__PREFIX__roles_external_auth_id_index" ON "__PREFIX__roles" ("external_auth_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__search_terms" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "term" TEXT COLLATE NOCASE NOT NULL CHECK (length("term") <= 180),
  "entity_type" TEXT NOT NULL CHECK (length("entity_type") <= 100),
  "entity_id" INTEGER NOT NULL CHECK ("entity_id" >= 0),
  "score" INTEGER NOT NULL CHECK ("score" BETWEEN -2147483648 AND 2147483647)
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__search_terms_term_index" ON "__PREFIX__search_terms" ("term");
CREATE INDEX IF NOT EXISTS "__PREFIX__search_terms_entity_type_index" ON "__PREFIX__search_terms" ("entity_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__search_terms_entity_type_e_7f149eec" ON "__PREFIX__search_terms" ("entity_type","entity_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__search_terms_score_index" ON "__PREFIX__search_terms" ("score");

CREATE TABLE IF NOT EXISTS "__PREFIX__sessions" (
  "id" TEXT COLLATE BINARY NOT NULL CHECK (length("id") <= 191),
  "user_id" INTEGER DEFAULT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "ip_address" TEXT DEFAULT NULL CHECK (length("ip_address") <= 45),
  "user_agent" TEXT DEFAULT NULL,
  "payload" TEXT NOT NULL,
  "last_activity" INTEGER NOT NULL CHECK ("last_activity" BETWEEN -2147483648 AND 2147483647)
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__sessions_id_unique" ON "__PREFIX__sessions" ("id");

CREATE TABLE IF NOT EXISTS "__PREFIX__settings" (
  "setting_key" TEXT COLLATE BINARY NOT NULL CHECK (length("setting_key") <= 191),
  "value" TEXT NOT NULL,
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "type" TEXT NOT NULL DEFAULT 'string' CHECK (length("type") <= 50),
  PRIMARY KEY ("setting_key")
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__slug_history" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "sluggable_type" TEXT NOT NULL CHECK (length("sluggable_type") <= 10),
  "sluggable_id" INTEGER NOT NULL CHECK ("sluggable_id" >= 0),
  "slug" TEXT COLLATE NOCASE NOT NULL CHECK (length("slug") <= 191),
  "parent_slug" TEXT COLLATE NOCASE DEFAULT NULL CHECK (length("parent_slug") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__slug_history_sluggable_type_index" ON "__PREFIX__slug_history" ("sluggable_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__slug_history_sluggable_id_index" ON "__PREFIX__slug_history" ("sluggable_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__slug_history_slug_index" ON "__PREFIX__slug_history" ("slug");
CREATE INDEX IF NOT EXISTS "__PREFIX__slug_history_parent_slug_index" ON "__PREFIX__slug_history" ("parent_slug");

CREATE TABLE IF NOT EXISTS "__PREFIX__social_accounts" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "driver" TEXT NOT NULL CHECK (length("driver") <= 191),
  "driver_id" TEXT COLLATE BINARY NOT NULL CHECK (length("driver_id") <= 191),
  "avatar" TEXT NOT NULL CHECK (length("avatar") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__social_accounts_user_id_index" ON "__PREFIX__social_accounts" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__social_accounts_driver_index" ON "__PREFIX__social_accounts" ("driver");

CREATE TABLE IF NOT EXISTS "__PREFIX__sort_rules" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "sequence" TEXT NOT NULL,
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS "__PREFIX__tags" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "entity_id" INTEGER NOT NULL CHECK ("entity_id" >= 0),
  "entity_type" TEXT NOT NULL CHECK (length("entity_type") <= 100),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "value" TEXT NOT NULL CHECK (length("value") <= 191),
  "order" INTEGER NOT NULL CHECK ("order" BETWEEN -2147483648 AND 2147483647),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__tags_name_index" ON "__PREFIX__tags" ("name");
CREATE INDEX IF NOT EXISTS "__PREFIX__tags_value_index" ON "__PREFIX__tags" ("value");
CREATE INDEX IF NOT EXISTS "__PREFIX__tags_order_index" ON "__PREFIX__tags" ("order");
CREATE INDEX IF NOT EXISTS "__PREFIX__tags_entity_id_entity_type_index" ON "__PREFIX__tags" ("entity_id","entity_type");

CREATE TABLE IF NOT EXISTS "__PREFIX__user_invites" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "token" TEXT COLLATE BINARY NOT NULL CHECK (length("token") <= 191),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__user_invites_user_id_index" ON "__PREFIX__user_invites" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__user_invites_token_index" ON "__PREFIX__user_invites" ("token");

CREATE TABLE IF NOT EXISTS "__PREFIX__users" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 191),
  "email" TEXT COLLATE NOCASE NOT NULL CHECK (length("email") <= 191),
  "password" TEXT COLLATE BINARY NOT NULL CHECK (length("password") <= 60),
  "remember_token" TEXT COLLATE BINARY DEFAULT NULL CHECK (length("remember_token") <= 100),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "email_confirmed" INTEGER NOT NULL DEFAULT 1 CHECK ("email_confirmed" IN (0, 1)),
  "image_id" INTEGER NOT NULL DEFAULT 0 CHECK ("image_id" BETWEEN -2147483648 AND 2147483647),
  "external_auth_id" TEXT COLLATE BINARY NOT NULL CHECK (length("external_auth_id") <= 191),
  "system_name" TEXT DEFAULT NULL CHECK (length("system_name") <= 191),
  "slug" TEXT COLLATE NOCASE NOT NULL CHECK (length("slug") <= 180)
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__users_email_unique" ON "__PREFIX__users" ("email");
CREATE UNIQUE INDEX IF NOT EXISTS "__PREFIX__users_slug_unique" ON "__PREFIX__users" ("slug");
CREATE INDEX IF NOT EXISTS "__PREFIX__users_external_auth_id_index" ON "__PREFIX__users" ("external_auth_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__users_system_name_index" ON "__PREFIX__users" ("system_name");

CREATE TABLE IF NOT EXISTS "__PREFIX__views" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "viewable_id" INTEGER NOT NULL CHECK ("viewable_id" >= 0),
  "viewable_type" TEXT NOT NULL CHECK (length("viewable_type") <= 191),
  "views" INTEGER NOT NULL CHECK ("views" BETWEEN -2147483648 AND 2147483647),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__views_user_id_index" ON "__PREFIX__views" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__views_viewable_id_index" ON "__PREFIX__views" ("viewable_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__views_updated_at_index" ON "__PREFIX__views" ("updated_at");
CREATE INDEX IF NOT EXISTS "__PREFIX__views_viewable_type_index" ON "__PREFIX__views" ("viewable_type");

CREATE TABLE IF NOT EXISTS "__PREFIX__watches" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN -2147483648 AND 2147483647),
  "watchable_id" INTEGER NOT NULL CHECK ("watchable_id" >= 0),
  "watchable_type" TEXT NOT NULL CHECK (length("watchable_type") <= 100),
  "level" INTEGER NOT NULL CHECK ("level" BETWEEN 0 AND 255),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__watchable_index" ON "__PREFIX__watches" ("watchable_id","watchable_type");
CREATE INDEX IF NOT EXISTS "__PREFIX__watches_user_id_index" ON "__PREFIX__watches" ("user_id");
CREATE INDEX IF NOT EXISTS "__PREFIX__watches_level_index" ON "__PREFIX__watches" ("level");

CREATE TABLE IF NOT EXISTS "__PREFIX__webhook_tracked_events" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "webhook_id" INTEGER NOT NULL CHECK ("webhook_id" BETWEEN -2147483648 AND 2147483647),
  "event" TEXT NOT NULL CHECK (length("event") <= 50),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__webhook_tracked_events_event_index" ON "__PREFIX__webhook_tracked_events" ("event");
CREATE INDEX IF NOT EXISTS "__PREFIX__webhook_tracked_events_web_19359d64" ON "__PREFIX__webhook_tracked_events" ("webhook_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__webhooks" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT CHECK ("id" BETWEEN 0 AND 4294967295),
  "name" TEXT COLLATE NOCASE NOT NULL CHECK (length("name") <= 150),
  "active" INTEGER NOT NULL CHECK ("active" IN (0, 1)),
  "endpoint" TEXT NOT NULL CHECK (length("endpoint") <= 500),
  "created_at" TEXT DEFAULT NULL,
  "updated_at" TEXT DEFAULT NULL,
  "timeout" INTEGER NOT NULL DEFAULT 3 CHECK ("timeout" BETWEEN 0 AND 4294967295),
  "last_error" TEXT NOT NULL DEFAULT '',
  "last_called_at" TEXT DEFAULT NULL,
  "last_errored_at" TEXT DEFAULT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__webhooks_name_index" ON "__PREFIX__webhooks" ("name");
CREATE INDEX IF NOT EXISTS "__PREFIX__webhooks_active_index" ON "__PREFIX__webhooks" ("active");

CREATE TABLE IF NOT EXISTS "__PREFIX__permission_role" (
  "permission_id" INTEGER NOT NULL CHECK ("permission_id" BETWEEN 0 AND 4294967295),
  "role_id" INTEGER NOT NULL CHECK ("role_id" BETWEEN 0 AND 4294967295),
  PRIMARY KEY ("permission_id","role_id"),
  CONSTRAINT "__PREFIX__permission_role_permission_id_foreign" FOREIGN KEY ("permission_id") REFERENCES "__PREFIX__role_permissions" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
  CONSTRAINT "__PREFIX__permission_role_role_id_foreign" FOREIGN KEY ("role_id") REFERENCES "__PREFIX__roles" ("id") ON DELETE CASCADE ON UPDATE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__permission_role_role_id_foreign" ON "__PREFIX__permission_role" ("role_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__role_user" (
  "user_id" INTEGER NOT NULL CHECK ("user_id" BETWEEN 0 AND 4294967295),
  "role_id" INTEGER NOT NULL CHECK ("role_id" BETWEEN 0 AND 4294967295),
  PRIMARY KEY ("user_id","role_id"),
  CONSTRAINT "__PREFIX__role_user_role_id_foreign" FOREIGN KEY ("role_id") REFERENCES "__PREFIX__roles" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
  CONSTRAINT "__PREFIX__role_user_user_id_foreign" FOREIGN KEY ("user_id") REFERENCES "__PREFIX__users" ("id") ON DELETE CASCADE ON UPDATE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS "__PREFIX__role_user_role_id_foreign" ON "__PREFIX__role_user" ("role_id");

CREATE TABLE IF NOT EXISTS "__PREFIX__oxshelf_entity_sequence" (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  last_id INTEGER NOT NULL CHECK (last_id >= 0)
) STRICT;
