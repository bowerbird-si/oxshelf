# oxshelf

Rust port of [`github.com/BookStackApp/BookStack`](https://github.com/BookStackApp/BookStack) v26.09.3: a self-hosted knowledge base and wiki built on Laravel for Rust.

OxShelf runs as a self-contained binary with embedded views, icons, 53 locales, and frontend bundles against MySQL 8.0+ or MariaDB 10.6+. It implements BookStack's entity hierarchy, `joint_permissions` authorization, Lexical/TinyMCE/Markdown editors, draw.io, full-text search, media storage modes, REST API, webhooks, queued notifications, HTML/PDF/Markdown/plaintext/ZIP exports, portable ZIP import, Visual Theme System, MFA, enterprise SSO, all 16 `bookstack:*` maintenance commands, an OAuth 2.1 MCP server, and optional OpenTelemetry trace export.

| If you want to… | Read |
| --- | --- |
| Install from source, configure MySQL or MariaDB, and boot for the first time | [Getting started](getting-started.md) |
| Look up BookStack-compatible `.env` keys, defaults, and validation errors | [Configuration](configuration.md) |
| Run maintenance CLI commands, utility routes, OpenTelemetry, proxies, systemd, or containers | [CLI and operations](cli-and-operations.md) |
| Integrate with the REST API, webhooks, audit log, or OAuth 2.1 MCP server | [MCP and REST API](mcp-and-api.md) |
| Cut over an existing BookStack v26.09.3 database and check PHP parity differences | [Migrating from PHP](migrating-from-php.md) |
| Pin, regenerate, and verify BookStack upstream schemas, permissions, and assets | [Tracking upstream](tracking-upstream.md) |
| Diagnose startup errors, collation checks, MFA/SSO warnings, or theme blockers | [Troubleshooting](troubleshooting.md) |
| Review trust boundaries, built-in hardening controls, and operator responsibilities | [Security](security.md) |

Community package, not affiliated with Laravel.
