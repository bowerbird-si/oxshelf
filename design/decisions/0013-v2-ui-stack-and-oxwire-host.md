# 0013 — OxShelf v2 UI stack, strict CSP, and multi-component Oxwire host

Date: 2026-12-10
Status: Superseded by [0016-inertia-vue-ui.md](0016-inertia-vue-ui.md) for interactive web UI
Linear: GIN-5033

## Context

OxShelf v1 (`v0.1.1`) shipped BookStack v26.09.3's server-rendered Blade views, vendored Material CSS/JS bundle, and TinyMCE alongside a single reactive screen (`/settings/audit`) embedded via `oxwire`. For v2, the approved visual direction (GIN-5032) calls for a flat, high-density, keyboard-first interface with a collapsible tree sidebar, top bar, `Cmd+K` command palette, `40rem` prose reading view, sticky TOC/backlinks rail, wide mode, phone drawers, and a dense shelf-grouped library table.

## Decision

1. **Front-end stack:** Stay on the Laravel-for-Rust monolith with **OxBlade (`0.5+`)**, **`oxblade-basecoat` (`0.2+`, Basecoat v1.3.0 / Tailwind CSS v4)**, **`oxwire` (`0.2.1+`, Livewire 4.4.11 CSP build)**, and small vanilla JS controllers. Do **not** adopt Leptos or WASM UI islands.
2. **Design tokens & assets:** Ship a reproducible build-time Tailwind CSS v4 bundle importing `basecoat.bundle.css` plus the unlayered `ox.css` token/override layer (8px radius, hue 264 blue accent, `--tw-shadow: 0 0 #0000` with `1px` rings, low-glare dark mode rendered server-side to prevent FOUC without inline scripts, and self-hosted Geist / Geist Mono fonts with no external font CDNs). Prebuilt assets live under `public/dist/` and embed into the binary via `build.rs` with zero runtime Node dependency.
3. **Multi-component Oxwire host boundary (`crates/oxshelf/src/web/wire.rs`):**
   - Replace the single-screen `audit_wire` boolean projection with a host-owned multi-component bridge over unified `/wire/update`, `/wire/livewire.csp.min.js`, and `/wire/{js,css}/{file}` endpoints under any configured `APP_URL` subpath mount.
   - On every mount and update, verify host CSRF before forwarding, seed the inner session only with server-derived `_token` and `_oxwire_bind` (`BindMode::Session`), discard inner `Set-Cookie` headers, and project the current authenticated host identity (`UserContext` + route metadata) via `ReplayExtension`.
   - Every registered Oxwire component MUST enforce its own per-resource authorization inside `guard`, `mount`, `update`, actions, and event listeners, bound to its original route and current permissions.
   - Require a stable `APP_KEY` across multi-worker deployments so snapshot HMAC keys match; clear session bindings on login rotation, logout, password change, MFA enforcement, or session replacement, and never allow an in-flight update to copy a stale binding into a replacement session.
4. **Strict CSP & `wire:navigate`:**
   - Default v2 pages enforce `'nonce-<fresh>' 'strict-dynamic'` with `wire.csp = true`, passing the response nonce into Laravel view context (`ApplyHostNonce`) so Oxwire script/style tags carry the matching nonce.
   - Persist only non-privileged sidebar UI preferences (collapsed/open state and scroll position) outside morphing roots; never persist a privileged authorized tree snapshot across authentication boundaries.
   - Force full document transitions at authentication boundaries and when crossing incompatible layouts or CSP policies (such as legacy `ALLOW_CONTENT_SCRIPTS=true` or legacy v1 `.blade.html` theme overrides).
   - Live data rendered by client controllers (such as hover preview cards) must use DOM `textContent` construction and never `innerHTML`.
5. **Product boundaries:** Never add an in-product "Ask the Wiki" / LLM chat UI (operators and users connect their own AI agents via the built-in OAuth 2.1 MCP server). Omit Git sync badges/filters from v2 UI until Two-Way Git Sync ships post-v2.

## Consequences

- OxShelf exercises `oxwire` and `oxblade-basecoat` across multiple real CSP-enforced screens, feeding any framework gaps back upstream with regression tests.
- Legacy v1 `.blade.html` theme overrides remain detected and reported by `oxshelf theme-migrate --preflight` and `oxshelf:migrate-from-bookstack`, with v2 theming standardized on CSS tokens, logo/favicon, and custom head slots.
