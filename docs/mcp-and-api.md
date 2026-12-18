# MCP and REST API

Use OxShelf's BookStack-compatible REST API, webhooks, audit log, and built-in OAuth 2.1 MCP server with least-privilege scopes and client attribution.

## REST API (`/api/*`)

OxShelf implements BookStack v26.09.3's REST API surface: 60 core content, collaboration, search, and administration routes, 15 export routes (`/api/{books,chapters,pages}/{id}/export/{html,pdf,markdown,plaintext,zip}`), and 5 portable ZIP import routes (`/api/imports*`). Alongside the preserved BookStack documentation routes (`GET <mount>/api`, `GET <mount>/api/docs`, `GET <mount>/api/docs/download?format=html|json`, and `GET <mount>/api/docs.json`), OxShelf publishes an **OpenAPI 3.1.0** specification at `GET <mount>/api/openapi.json` and a self-hosted, strict-CSP **Scalar API Reference** at `GET <mount>/api/reference`.

### OpenAPI 3.1 (`/api/openapi.json`) and self-hosted Scalar (`/api/reference`)

- **`GET <mount>/api/openapi.json`:** Requires `Permission::AccessApi` (accepting API tokens or GET-only session cookies), honors `API_REQUESTS_PER_MIN`, emits `Cache-Control: private, no-store`, sets `servers[0].url` to `APP_URL` (preserving subpath mounts), documents all 80+ BookStack REST endpoints with nested JSON Schema 2020-12 request bodies (`role_permissions`, conditional `fallback_permissions` `if`/`then`, `roles`, `permissions`), multipart/binary uploads, `application/octet-stream` forced-download exports, `PaginatedList`, and `ErrorEnvelope`.
- **`GET <mount>/api/reference`:** Requires a signed-in member holding `Permission::AccessApi`. Serves the pinned, self-hosted `@scalar/api-reference` bundle (`/dist/scalar.js` and `/dist/scalar.css`, zero external CDN or font fetches, zero LLM/chat code) under a dedicated strict nonce-based CSP (`default-src 'none'; script-src 'nonce-…' 'strict-dynamic'; style-src 'self' 'nonce-…'; connect-src 'self'`) regardless of `ALLOWED_STYLE_SOURCES`.
- **Legacy compatibility:** `/api`, `/api/docs`, `/api/docs/download`, and `/api/docs.json` remain unchanged for existing BookStack integrations and scripts.

### Authentication precedence and API tokens

`/api/*` follows BookStack's exact session-over-token precedence:

1. **Session cookie first (GET-only):** If the request sends the configured `SESSION_COOKIE_NAME` cookie (default `oxshelf_session`), OxShelf authenticates via that session and ignores any `Authorization` header. Duplicate session cookies with the same name are rejected as ambiguous. The signed-in user must have app access and `Permission::AccessApi` (`access-api`), and **only `GET` requests are allowed** over session cookies — non-`GET` methods fail before any `_method` override is evaluated with HTTP `403` (`ApiAuthError::CookieGetOnly`: `"Only GET requests are allowed when using the API with cookie-based authentication"`), except that cookie-authenticated `HEAD` on a ZIP export route (`/api/{books,chapters,pages}/{id}/export/zip`) returns HTTP `401` (`Unauthorized`) matching BookStack's token-required ZIP export guard.
2. **API token authentication:** Without a session cookie, send `Authorization: Token <token_id>:<secret>`:
   ```sh
   curl -H "Authorization: Token <token-id>:<token-secret>" \
     "https://wiki.example.test/api/books?count=20&sort=-updated_at"
   ```
   OxShelf rejects headers with extra colons (`401`), verifies the bcrypt hash in `api_tokens.secret`, checks `expires_at <= today` in `APP_TIMEZONE` (`403`), rejects tokens belonging to the `public` system user (`403`) or accounts awaiting email confirmation (`401`), and requires `Permission::AccessApi` (`403`). Form and multipart `POST` requests authenticated by API token support `_method` overrides (`PUT`, `PATCH`, `DELETE`).
3. **Managing API tokens:** Manage tokens in the web UI under `/api-tokens/{userId}/create` and `/api-tokens/{userId}/{tokenId}`. Raw token secrets are shown once on creation and never stored in plaintext or returned in listings. Non-admin `users-manage` users cannot manage tokens belonging to administrators or the `public` system user.

### Rate limiting and error envelope

- `API_REQUESTS_PER_MIN` (default `180`) enforces per-authenticated-user sliding-window throttling, emitting `X-RateLimit-Limit`, `X-RateLimit-Remaining`, and (on `429 Too Many Requests`) `Retry-After`.
- `/api/*` failures return BookStack's nested JSON envelope below, with one endpoint-specific exception on `/api/imports*` permission denials (`content-import` missing): JSON-preferring clients (`Accept` highest-priority media type `/json` or `+json`) receive HTTP `403` with a flat `{"error": "<message>"}` body, while non-JSON browser clients receive a `302` redirect to `<mount>/`:
  ```json
  {
    "error": {
      "code": 422,
      "message": "The given data was invalid.",
      "validation": {
        "name": ["The name field is required."]
      }
    }
  }
  ```

### Listing, sorting, and filtering (`ListingResponseBuilder`)

Collection endpoints return `{"data": [...], "total": <filtered_count>}` and accept:

- `count` — default `API_DEFAULT_ITEM_COUNT` (`100`), clamped to `1..=API_MAX_ITEM_COUNT` (default `500`).
- `offset` — non-negative integer offset (default `0`).
- `sort` — `field`, `+field`, or `-field` validated against the endpoint's allowlisted fields (unknown fields fall back to the first allowed field while keeping `-` descending direction).
- `filter[field:op]=value` — supports all 7 BookStack operators: `eq` (default if omitted or unknown), `ne`, `gt`, `lt`, `gte`, `lte`, and `like`. Unknown fields are ignored and every value is bound as a SQL parameter on top of `PermissionApplicator` visibility queries.

Create a page and query filtered collections with an API token:

```sh
# Filter books updated after a date, sorted newest first
curl -fsS --globoff -H "Authorization: Token <token-id>:<token-secret>" \
  "https://wiki.example.test/api/books?filter[updated_at:gte]=2026-01-01&sort=-updated_at&count=25"

# Create a page inside book 7
curl -fsS -X POST -H "Authorization: Token <token-id>:<token-secret>" \
  -H "Content-Type: application/json" \
  "https://wiki.example.test/api/pages" \
  -d '{"book_id": 7, "name": "Architecture", "html": "<p>Overview</p>"}'
```

### Endpoint groups

- **Content and collaboration:** `/api/shelves`, `/api/books`, `/api/chapters`, `/api/pages`, `/api/attachments`, `/api/image-gallery` (plus `/url/data` and `/{id}/data`), `/api/comments`.
- **Search and tags:** `/api/search`, `/api/search/book/{id}`, `/api/search/chapter/{id}`, `/api/tags/names`, `/api/tags/values-for-name`.
- **Exports and imports:** `/api/{books,chapters,pages}/{id}/export/{html,pdf,markdown,plaintext,zip}` (requires `content-export`) and `/api/imports` (requires `content-import`).
- **Administration:** `/api/content-permissions/{contentType}/{contentId}`, `/api/recycle-bin`, `/api/roles`, `/api/users`, `/api/system`, `/api/audit-log` (requires both `settings-manage` and `users-manage`).

### Webhooks, watch digests, and audit log

- **Signed webhooks and delivery inspector (`/settings/webhooks`, requires `settings-manage`):** Subscribe to specific `ActivityType` event keys or `all` using BookStack's exact JSON payload shape. Per-webhook HMAC-SHA256 signing (`X-OxShelf-Signature: t=<unix>,v1=<hex>`), dual-signature zero-downtime key rotation, stable `X-OxShelf-Delivery` ULID headers, cross-origin redirect blocking, configurable retries, opt-in sanitized response excerpts, and the live delivery inspector are documented in [Signed webhooks, delivery logs, and watch digests](webhooks-and-digests.md).
- **Watch digests (`/my-account/notifications` and `notifications:send-digests`):** Users can opt into `hourly` or `daily` batched email digests with full send-time permission re-verification (see [Watch digests](webhooks-and-digests.md#watch-digests)).
- **Audit log (`/settings/audit` and `GET /api/audit-log`):** Records mutations across web, REST API, CLI, and MCP in `activities` with client IPs masked by `IP_ADDRESS_PRECISION` (`0..=4`). Filterable by `event`, `user`, `date_from`, `date_to`, and `ip`.

## Built-in OAuth 2.1 MCP server (`/mcp`)

OxShelf includes a built-in Streamable HTTP JSON-RPC 2.0 MCP server at `POST <mount>/mcp` supporting protocol versions `2025-11-25`, `2025-06-18`, and `2025-03-26` (2 MiB request body cap). Outside `APP_ENV=local` and `APP_ENV=testing`, `MCP_ENABLED=true` requires an `https://` `APP_URL`.

### Discovery and OAuth 2.1 endpoints

Discovery URLs are mount-aware and sit at the origin root per RFC 9728 and RFC 8414:

| Endpoint | Root mount (`https://wiki.example.test`) | Subpath mount (`https://wiki.example.test/kb`) |
| --- | --- | --- |
| Protected Resource Metadata (RFC 9728) | `GET /.well-known/oauth-protected-resource/mcp` (also `/.well-known/oauth-protected-resource`) | `GET /.well-known/oauth-protected-resource/kb/mcp` |
| Authorization Server Metadata (RFC 8414) | `GET /.well-known/oauth-authorization-server` | `GET /.well-known/oauth-authorization-server/kb` |
| Dynamic Client Registration (RFC 7591) | `POST /oauth/register` | `POST /kb/oauth/register` |
| Authorization endpoint (PKCE S256 required) | `GET /oauth/authorize` | `GET /kb/oauth/authorize` |
| Browser consent page | `GET/POST /oauth/approve/{id}` | `GET/POST /kb/oauth/approve/{id}` |
| Token exchange and rotation | `POST /oauth/token` | `POST /kb/oauth/token` |
| Token revocation (RFC 7009) | `POST /oauth/revoke` | `POST /kb/oauth/revoke` |
| MCP endpoint | `POST /mcp` | `POST /kb/mcp` |

Clients can register through Dynamic Client Registration (`MCP_OAUTH_DCR=true`) or Client Identifier Metadata Documents (`MCP_OAUTH_CIMD=true`, fetched over HTTPS port 443 with DNS pinning and zero redirects). Browser `Origin` headers on `/mcp` are rejected unless they match `APP_URL`'s origin or an entry in `MCP_ALLOWED_ORIGINS`.

### Permissions (`access-mcp`) and least-privilege scopes

MCP access is gated by two independent layers checked live on every request:

1. **Role and account eligibility:** The user must be a non-guest account with confirmed email, live MFA compliance (when any role enforces MFA), and the dedicated `access-mcp` role permission. On fresh installs and one-way BookStack upgrades, `access-mcp` is seeded once from roles holding `access-api`; administrators can subsequently grant or revoke it independently in role settings.
2. **OAuth scopes:**
   - **`mcp:read` (default):** Unauthenticated `POST /mcp` returns HTTP `401` with `WWW-Authenticate: Bearer resource_metadata="...", scope="mcp:read offline_access"`. It never requests write or delete scopes by default.
   - **`mcp:write` (opt-in):** Required to create or modify wiki content, tags, comments, or restore revisions.
   - **`mcp:delete` (opt-in):** Required to move entities to the recycle bin or delete comments.

Calling a tool without its required scope returns HTTP `403` with `WWW-Authenticate: Bearer error="insufficient_scope", scope="<needed>", resource_metadata="..."`. Every tool also enforces BookStack's exact `joint_permissions` rules — including checking `Permission::RevisionViewAll` separately from page view on revision tools.

### Available MCP tools

| Scope | Tools |
| --- | --- |
| `mcp:read` | `search_wiki`, `list_shelves`, `get_shelf`, `list_books`, `get_book`, `list_chapters`, `get_chapter`, `list_pages`, `get_page`, `list_tags`, `list_comments`, `list_page_revisions`, `get_page_revision` |
| `mcp:write` | `create_shelf`, `update_shelf`, `create_book`, `update_book`, `create_chapter`, `update_chapter`, `create_page`, `update_page`, `restore_page_revision`, `create_comment`, `update_comment`, `update_entity_tags` |
| `mcp:delete` | `delete_shelf`, `delete_book`, `delete_chapter`, `delete_page`, `delete_comment` |

All list and search tools cap `limit` at `50` items (default `20`). When optional [hybrid search](hybrid-search.md) is enabled (`EMBEDDINGS_PROVIDER=ollama` or `openai_compatible`), `search_wiki` sends the caller's query text to the configured embeddings provider over OxShelf's SSRF-hardened, no-redirect HTTP client to blend permission-filtered lexical and semantic RRF rankings and return matching section anchors (falling back to lexical results if the provider request fails). With embeddings disabled (`EMBEDDINGS_PROVIDER=none`, the default), MCP tools perform zero outbound HTTP traffic. No MCP tool performs arbitrary caller-supplied URL fetches or local filesystem reads, and submitted HTML/Markdown passes through `laravel-rust-purifier` while keeping `oxshelf_page_extensions.doc` synchronized.

### Optimistic concurrency (`expected_revision_count`)

To prevent an autonomous agent from overwriting edits made by humans or other clients while reasoning, `update_page` and `restore_page_revision` require `expected_revision_count` (matching the `revision_count` returned by `get_page`):

- Inside the domain write lock, OxShelf checks `page.revision_count == expected_revision_count`.
- On mismatch, OxShelf aborts the write without modifying the page and returns a conflict result carrying the live `current_revision_count` and `updated_at` so the client can re-read and reconcile before retrying.

Example JSON-RPC 2.0 `tools/call` request (send `Accept: application/json, text/event-stream` and `Authorization: Bearer <access-token>`):

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "tools/call",
  "params": {
    "name": "update_page",
    "arguments": {
      "id": 42,
      "expected_revision_count": 3,
      "html": "<p>Updated text.</p>",
      "summary": "Fix link"
    }
  }
}
```

When `revision_count` has advanced before the write acquires the lock, `result.structuredContent` returns:

```json
{
  "error": "revision_conflict",
  "current_revision_count": 4,
  "updated_at": "2026-12-07T14:30:00Z"
}
```

### Client and user attribution

Every MCP mutation records the authenticated user as the BookStack author while storing server-derived OAuth client metadata in `{prefix}mcp_revision_attributions` and `{prefix}mcp_activity_attributions`:

- Attribution is derived strictly from the verified grant and client record (`client_verdict`, `client_host`, `client_name`, `client_id`, `client_family`), never from tool arguments.
- Clients are classified as `Verified`, `LocalProgram`, `Unreviewed`, or `Lookalike` (detecting Unicode confusables impersonating `"OxShelf"`, `"BookStack"`, `APP_NAME`, or known clients) on both the browser approval page and attribution records.
- Foreign keys to grants use `ON DELETE SET NULL`, so historical attribution survives token revocation and grant pruning.
- Users can open **MCP Server & Connections** at `<mount>/my-account/auth#mcp-connections` (also linked from the user menu, account sidebar, and `Cmd+K` command palette) to copy the instance's MCP endpoint URL, client setup snippets, and OAuth 2.1 discovery metadata, check `access-mcp` permission status, and revoke connected MCP apps. Revoking via `POST <mount>/oauth/revoke` or resetting a user's MFA via web or `bookstack:reset-mfa` revokes active grants immediately.

## Next steps

- Copy complete OAuth 2.1 MCP and REST API `curl` recipes from the [Cookbook](cookbook.md).
- Configure MCP token TTLs, rate limits, and `MCP_ALLOWED_ORIGINS` in [Configuration](configuration.md).
- Review OAuth 2.1 and REST API trust boundaries in [Security](security.md).
