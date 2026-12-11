# oxshelf

Self-hosted knowledge base and wiki built on Laravel for Rust, compatible with BookStack v26.09.3 databases, assets, themes, and REST APIs.

OxShelf runs as a single executable with embedded views, icons, 53 locales, and strict-CSP v2 frontend bundles against PostgreSQL, SQLite, MySQL 8.0+, or MariaDB 10.6+. It implements BookStack's entity hierarchy, `joint_permissions` authorization, inline Tiptap block and CodeMirror 6 Markdown editors (with legacy Lexical/TinyMCE/Markdown compatibility), draw.io, nested sub-pages and `[[wikilinks]]`, full-text search, media storage modes, REST API, webhooks, queued notifications, HTML/PDF/Markdown/plaintext/ZIP exports, portable ZIP import, Visual Theme System, MFA, enterprise SSO, `oxshelf migrate-db`, all 16 `bookstack:*` maintenance commands, an OAuth 2.1 MCP server, and optional OpenTelemetry trace export.

## Start

| If you want to… | Read |
| --- | --- |
| Install the binary or container, configure MySQL or MariaDB, and boot for the first time | [Getting started](getting-started.md) |

## Guides

| If you want to… | Read |
| --- | --- |
| Look up BookStack-compatible `.env` keys, defaults, and validation errors | [Configuration](configuration.md) |
| Run maintenance CLI commands, utility routes, OpenTelemetry, proxies, systemd, or containers | [CLI and operations](cli-and-operations.md) |
| Integrate with the REST API, webhooks, audit log, or OAuth 2.1 MCP server | [MCP and REST API](mcp-and-api.md) |
| Review trust boundaries, built-in hardening controls, and operator responsibilities | [Security](security.md) |

## Cookbook

| If you want to… | Read |
| --- | --- |
| Copy deployment and integration recipes for SSO, MCP edits, S3 storage, API automation, and themes | [Cookbook](cookbook.md) |

## Reference

| If you want to… | Read |
| --- | --- |
| Diagnose startup errors, collation checks, MFA/SSO warnings, or theme blockers | [Troubleshooting](troubleshooting.md) |
| Pin, regenerate, and verify BookStack upstream schemas, permissions, and assets | [Tracking upstream](tracking-upstream.md) |

## Migrating

| If you want to… | Read |
| --- | --- |
| Cut over an existing BookStack v26.09.3 database and check PHP parity differences | [Migrating from PHP](migrating-from-php.md) |

Community package, not affiliated with Laravel.
