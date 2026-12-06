# ADR 0007: OxShelf M3 split — common M3-base plus independent M3a/M3b/M3c PRs

- **Date:** 2026-12-07
- **Status:** Accepted

## Context

OxShelf M3 (`GIN-4908`) delivers BookStack `v26.09.3`'s core REST API (all 60 non-export/non-import `/api/*` endpoints plus `/api/docs`, `/api/docs/download`, `/api/docs.json`, and `/api-tokens/*` management UI), audit log (`activities` with `IP_ADDRESS_PRECISION` masking and `/settings/audit`), webhooks (with exact `WebhookFormatter` payloads, queued delivery, and DNS-pinned `SsrUrlValidator`), and watches/comment `@mentions` queued notifications over SMTP and Sendmail.

Building on M2's staged PR pattern (ADR 0005), separating shared API auth/listing/activity/mail primitives from the endpoint tracks keeps every PR focused, conflict-free, and cleanly auditable while staying strictly within existing workspace crates (`oxshelf-core`, `oxshelf-mail`, `oxshelf-views`, `oxshelf`) with zero new standalone crates.

## Decision

1. **No new standalone crates:** M3 extends `oxshelf-mail` (adding Sendmail transport alongside SMTP/Array/Log), `oxshelf-core` (`api_tokens`, `listing`, `activity`, `webhooks`, `notifications`, `ssr`), `oxshelf-views` (5 `api-docs` views alongside the already-migrated audit, webhook, API-token, and notification views), and `oxshelf` (`web/api/*`, `/api/docs`, `/api-tokens/*`, `/settings/audit`, `/settings/webhooks*`, `/my-account/notifications`).
2. **Staged M3 delivery starting with a common `M3-base` PR:**
   - **M3-base (`feat/gin-4908-m3-base`):** Land first into `main`.
     - Extends `design/SPEC.md`, `design/threat-model.md` (T13–T15), and records this ADR.
     - Extends `oxshelf-mail` with `Driver::Sendmail` / `SendmailTransport` (`MAIL_SENDMAIL_COMMAND`, direct argv execution with zero shell interpolation).
     - Adds M3 config accessors in `oxshelf-core::config` (`API_DEFAULT_ITEM_COUNT`, `API_MAX_ITEM_COUNT`, `API_REQUESTS_PER_MIN`, `IP_ADDRESS_PRECISION`, `ALLOWED_SSR_HOSTS`, `OXSHELF_ALLOW_INTERNAL_SSR`).
     - Adds `oxshelf-core::api_tokens` (`ApiToken`, `ApiTokenRepo`, `ApiTokenGuard` verification matching `Token <id>:<secret>`, bcrypt secret check, expiry `<= now`, `access-api`, email-confirmation check, and non-admin-cannot-manage-admin guard).
     - Adds `oxshelf-core::listing` (`ListingQuery`, `ListingFilter`, `ListingPage`, exact 7 BookStack operators `eq`/`ne`/`gt`/`lt`/`gte`/`lte`/`like`, explicit allowlisted columns, `count`/`offset`/`sort` clamping).
     - Adds `oxshelf-core::activity` (`ActivityType` constants + `all()`, `IpFormatter` matching BookStack IPv4/IPv6 precision `0..=4`, activity record query/write helpers, and post-commit `ActivityDispatcher` hook slot).
     - Adds `crates/oxshelf/src/web/api/mod.rs` and wires `/api/*` (excluding web `/api/docs` and `/api/docs/download`) through BookStack's exact `StartSessionIfCookieExists` + `ApiAuthenticate` precedence (session cookie takes precedence over `Authorization` header, GET-only for cookie auth, `access-api` + `hasAppAccess()`), per-user `API_REQUESTS_PER_MIN` rate limiting (`429` + rate-limit headers), BookStack JSON error envelopes `{error: {code, message, validation?}}`, and modular route slots for M3a/M3b.
   - **M3a (`feat/gin-4908-m3a-api-content`):** All 37 content & collaboration REST API routes — `/api/shelves` (5), `/api/books` (5), `/api/chapters` (5), `/api/pages` (5), `/api/attachments` (5), `/api/image-gallery` (7), and `/api/comments` (5) — matching BookStack JSON shapes, multipart uploads, permission checks, and `ListingResponseBuilder` filters/sorts.
   - **M3b (`feat/gin-4908-m3b-api-admin-search-docs`):** All remaining 23 REST API routes plus web API docs & token UI — `/api/search*` (3), `/api/tags/*` (2), `/api/content-permissions/{type}/{id}` (2), `/api/recycle-bin*` (3), `/api/roles` (5), `/api/users` (5), `/api/system` (1), `/api/audit-log` (1), `/api/docs.json` (1), migrated `api-docs/*.blade.html` views for `GET /api/docs` & `GET /api/docs/download`, and `GET/POST/PUT/DELETE /api-tokens/{userId}/*` web CRUD routes.
   - **M3c (`feat/gin-4908-m3c-audit-webhooks-notifications`):** Full `ActivityLogger` wiring across web and API mutations + `views` tracking + `GET /settings/audit`, Webhooks CRUD (`/settings/webhooks*`) + `WebhookFormatter` + DNS-pinned `SsrUrlValidator` + DB-queued `DispatchWebhookJob`, and `EntityWatchers` + `NotificationManager` (all 4 handlers: page create, page update, comment create, comment `@mention`) + `/my-account/notifications` + DB-queued SMTP/Sendmail/Array/Log delivery + end-to-end M3 cross-feature tests against captured mail and HTTP webhook sinks.
3. **DNS-pinned SSRF defense for webhooks:** BookStack's `ALLOWED_SSR_HOSTS` (default `*`) is preserved for pattern matching, and OxShelf adds DNS resolution + private/loopback/link-local/CGNAT/multicast/reserved IPv4 & IPv6 blocking (including IPv4-mapped IPv6) with socket pinning (`resolve_to_addrs`) and per-hop redirect revalidation. Internal/loopback targets are denied by default even under wildcard `*` unless the operator explicitly opts in via `OXSHELF_ALLOW_INTERNAL_SSR=true` or names the literal internal host/IP explicitly in `ALLOWED_SSR_HOSTS`.

## Consequences

- `M3a` and `M3b` branch cleanly off `M3-base` in parallel with zero file contention (separate submodules and test binaries).
- `M3c` lands on top of `M3a` + `M3b` so its integration tests validate the full M3 pipeline (REST API mutation -> masked audit log -> DNS-pinned webhook delivery -> watch/mention queued email notification).
- Exports (`/api/{pages,chapters,books}/{id}/export/*`) and ZIP imports (`/api/imports*`) remain explicitly scoped to M4 (`GIN-4909`) per the roadmap.
