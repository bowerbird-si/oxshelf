# 0016 — Inertia.js v3 + Vue 3 + Reka UI + TipTap v3 web UI

Date: 2026-12-17
Status: Accepted (supersedes 0013 for interactive web UI)
Linear: GIN-5547

## Context

ADR 0013 introduced a Basecoat/Tailwind v4 reading and editing shell backed by `oxwire` (Livewire 4 CSP build) alongside legacy BookStack Blade templates for administration, settings, and forms. In practice, splitting the product between server-morphed OxWire fragments, legacy Blade form views, and bespoke vanilla-JS editor islands made visual polish uneven across admin settings, comments, and the block editor, while requiring snapshot HMAC state (`_oxwire_bind`), temporary upload staging (`storage/framework/oxwire-tmp`), and custom client controllers.

For `oxshelf 0.3.0` (on `laravel-rust 0.4` and `oxblade 0.7`), the web UI needs a unified component architecture with a high-craft reading experience, world-class TipTap v3 block authoring, CodeMirror 6 Markdown source editing, threaded comments, and consistent admin/account screens under strict CSP (`script-src 'nonce-...' 'strict-dynamic'` and optional `style-src 'self' 'nonce-...'`).

## Decision

1. **Unified Inertia.js v3 + Vue 3 frontend (`frontend/`):**
   - Rewrite all interactive web screens (wiki home, library, shelves, books, chapters, page reader, block/Markdown editor, page creation, revisions, move/copy/delete/permissions/references, knowledge graph, search, tags, favourites, imports, user profile, account settings, API tokens, admin settings, roles, users, audit log, webhooks, duplicates, maintenance, recycle bin, auth, MFA, and MCP OAuth consent) as Vue 3 single-file components rendered via **Inertia.js v3** (`@inertiajs/vue3`).
   - Standardize UI primitives on **Reka UI** (`reka-ui`) and **Tailwind CSS v4** (shadcn-vue design tokens, Geist / Geist Mono self-hosted fonts, low-glare dark mode hydrated server-side on `<html class="dark">` to prevent FOUC).
   - Build the frontend with **Vite 8** into `crates/oxshelf/public/dist/app/` (`manifest.json` + code-split hashed JS/CSS chunks) and keep standalone vendor assets (`mermaid*.js`, `scalar.*`) built via `frontend/build-editor.mjs` with full license attribution in `crates/oxshelf/resources/licenses/editor-dist-js.txt`. All assets embed into the single `oxshelf` binary via `build.rs` with zero runtime Node dependency.
   - Code-split heavy authoring modules (`PageEdit`, `MarkdownSourceEditor`, `lowlight`, `mermaid`) so plain reading routes never download editor, Markdown, or diagram bundles.

2. **Server-side Inertia protocol and security boundary (`crates/oxshelf/src/web/inertia.rs`):**
   - Implement the Inertia v3 protocol directly in Rust: initial full-page loads emit a strict-CSP HTML5 shell carrying `<script id="app-page" type="application/json">`, `<meta name="csrf-token">`, `<meta name="oxshelf-mount">`, `<meta property="csp-nonce">`, and the nonce-tagged Vite entry script; `X-Inertia: true` navigations return JSON page payloads (with partial-reload filtering on `X-Inertia-Partial-Component` / `X-Inertia-Partial-Data`).
   - Compute `effective_version_and_policy` from the Vite manifest hash, active CSP policy, authenticated actor ID, and session ID, emitting `X-OxShelf-Shell-Policy: inertia-{strict|full}-<hash>` and embedding that fingerprint in Inertia's `version` field. Any CSP policy transition, login, logout, or session swap automatically triggers a `409 Conflict` + `X-Inertia-Location` hard browser reload instead of SPA-swapping across security contexts.
   - Preserve constant-time CSRF enforcement on all state-changing routes, session rotation on auth/MFA transitions, mount confinement via `APP_URL`, and `303 See Other` redirects for Inertia `PUT`/`PATCH`/`DELETE` form submissions.

3. **Same-origin `/ajax/ui/*` JSON endpoints (`crates/oxshelf/src/web/inertia_api.rs`):**
   - Replace `/wire/*` and `oxwire` components with typed, CSRF-protected JSON/multipart endpoints under `/ajax/ui/*` for lazy sidebar book navigation (`/ajax/ui/nav/book/{id}`), Cmd+K search (`/ajax/ui/search`), threaded page comments (`/ajax/ui/pages/{id}/comments`), page attachments (`/ajax/ui/pages/{id}/attachments`), favourites (`/ajax/ui/favourites/toggle`), watches (`/ajax/ui/watches/update`), workflow status (`/ajax/ui/pages/{id}/status`), library bulk actions (`/ajax/ui/library/bulk-{move,delete}`), dark-mode preferences (`/ajax/ui/preferences/theme`), and webhook delivery inspection (`/ajax/ui/webhooks/{id}/deliveries`).
   - Every `/ajax/ui/*` handler re-verifies authentication, CSRF (on mutations), and live per-resource permissions under the domain lock.
   - Remove the `oxwire` dependency and `storage/framework/oxwire-tmp`.

4. **Strict-CSP compliance including nonce-only styles:**
   - Expose the per-request CSP nonce via `<meta property="csp-nonce">` and forward it to Reka UI (`<ConfigProvider :nonce>` and `<SelectViewport :nonce>`), TipTap (`useEditor({ injectNonce })`), and CodeMirror 6 (`EditorView.cspNonce.of(nonce)`).
   - Position floating toolbars, slash/mention/wikilink menus, and hover previews via CSSOM property updates rather than inline `style` attribute strings, and construct syntax-highlighted code spans and hover preview cards with DOM text nodes (`createTextNode` / Vue interpolation) rather than `innerHTML`.

5. **World-class TipTap v3 block editor and CodeMirror 6 Markdown source mode:**
   - Mount TipTap v3 (`@tiptap/vue-3` + `@tiptap/core`) with custom Vue node views (`CodeBlockNodeView`, `CalloutNodeView`, `DetailsNodeView`, `MermaidNodeView`, `ImageNodeView`, `DrawingNodeView`, `TaskItemNodeView`), slash command menu (`/`), wikilink picker (`[[`), mention picker (`@`), floating bubble menu, table toolbar, media gallery picker, and page inspector sheet (tags, template toggle, revision summary, document stats, and outline).
   - Keep `oxshelf_core::doc` (`doc_schema_version = 1`), debounced private autosave drafts, monotonic `draft_generation`, optimistic `revision_count` conflict detection + recovery (`Reload latest`, stale-draft inspection/rebase), and lossy conversion confirmation dialogs intact.

6. **Preserved Blade surface and framework upgrade:**
   - Keep `oxblade` (`0.7`) and `oxblade-basecoat` (`0.4`) for HTML/PDF/contained exports, outbound HTML emails, standalone `/licenses`, standalone strict-CSP Scalar (`/api/reference`), and Visual Theme System `.blade.html` overrides.
   - Upgrade to `laravel-rust 0.4` and the matching `0.3`/`0.4`/`0.6`/`0.7` companion crates.

## Consequences

- **Removed:** `oxwire` crate dependency, `/wire/*` endpoints, and `storage/framework/oxwire-tmp`.
- **Unified UX:** Every wiki, editor, comments, account, and admin screen shares one Reka UI / Tailwind v4 design system, keyboard-first navigation, and strict-CSP runtime verified by headless Chromium CDP tests under both default CSP and nonce-only `style-src 'self' 'nonce-...'`.
- **Single binary preserved:** All compiled Vite chunks, Geist fonts, vendor bundles, views, icons, and 53 locales remain embedded in the `oxshelf` binary with reproducible builds via `cd frontend && npm ci && npm run build`.
