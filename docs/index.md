# oxshelf

Self-hosted knowledge base and wiki built on Laravel for Rust, compatible with BookStack v26.09.3 databases, assets, themes, and REST APIs.

OxShelf runs as a single executable with embedded views, icons, 53 locales, and strict-CSP Inertia.js + Vue 3 frontend bundles against PostgreSQL, SQLite, MySQL 8.0+, or MariaDB 10.6+. It implements BookStack's entity hierarchy, `joint_permissions` authorization, a TipTap v3 block editor and CodeMirror 6 Markdown source editor (with legacy Lexical/TinyMCE/Markdown compatibility), threaded comments, Mermaid diagrams, draw.io drawings and preserved Excalidraw scene payloads, nested sub-pages, `[[wikilinks]]`, backlinks, hover previews, a local knowledge graph, optional RRF hybrid search and near-duplicate detection, media storage modes, OpenAPI 3.1 + self-hosted Scalar reference docs alongside legacy `/api/docs`, HMAC-signed webhooks with key rotation and a live delivery inspector, watch digests, HTML/PDF/Markdown/plaintext/ZIP exports, portable ZIP import, Visual Theme System, MFA, enterprise SSO, `oxshelf migrate-db`, all 16 `bookstack:*` maintenance commands, an OAuth 2.1 MCP server, and optional OpenTelemetry trace export.

## Start

| If you want to… | Read |
| --- | --- |
| Install the binary or container, configure SQLite, PostgreSQL, MySQL, or MariaDB, and boot for the first time | [Getting started](getting-started.md) |

## Guides

| If you want to… | Read |
| --- | --- |
| Author pages with the inline Tiptap block editor, CodeMirror Markdown, Mermaid, drawings, and drafts | [Block editor, Markdown, and authoring](editor-and-authoring.md) |
| Organize nested sub-pages, `[[wikilinks]]`, backlinks, hover previews, local graph, and workflow status | [Sub-pages, wikilinks, and knowledge graph](knowledge-graph.md) |
| Serve a folder of Markdown files as a read-only book and keep it current with a timer | [Markdown folder mirror](markdown-mirror.md) |
| Enable optional semantic RRF hybrid search (`pgvector` / Ollama / OpenAI-compatible) and near-duplicate detection | [Hybrid search and near-duplicates](hybrid-search.md) |
| Sign and rotate outbound webhooks, inspect delivery retries, or schedule hourly/daily watch digests | [Signed webhooks, delivery logs, and watch digests](webhooks-and-digests.md) |
| Choose between PostgreSQL, SQLite, MySQL, and MariaDB or cut over engines with `oxshelf migrate-db` | [Multi-database engines and `migrate-db`](multi-database.md) |
| Let only members of your GitHub organizations sign in, or make GitHub the only way in | [GitHub sign-in for an organization](github-sign-in.md) |
| Look up BookStack-compatible `.env` keys, defaults, and validation errors | [Configuration](configuration.md) |
| Run maintenance CLI commands, utility routes, OpenTelemetry, proxies, systemd, or containers | [CLI and operations](cli-and-operations.md) |
| Integrate with the REST API, OpenAPI 3.1 / Scalar, audit log, or OAuth 2.1 MCP server | [MCP and REST API](mcp-and-api.md) |
| Review trust boundaries, built-in hardening controls, and operator responsibilities | [Security](security.md) |

## Cookbook

| If you want to… | Read |
| --- | --- |
| Copy deployment and integration recipes for SSO, MCP edits, Ollama hybrid search, digest timers, S3, and themes | [Cookbook](cookbook.md) |

## Reference

| If you want to… | Read |
| --- | --- |
| Diagnose startup errors, collation checks, embeddings egress, MFA/SSO warnings, or theme blockers | [Troubleshooting](troubleshooting.md) |
| Pin, regenerate, and verify BookStack upstream schemas, permissions, and assets | [Tracking upstream](tracking-upstream.md) |

## Migrating

| If you want to… | Read |
| --- | --- |
| Cut over an existing BookStack v26.09.3 database (in-place or cross-engine) and check PHP parity differences | [Migrating from PHP](migrating-from-php.md) |

Community package, not affiliated with Laravel.
