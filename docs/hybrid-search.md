# Hybrid search and near-duplicate detection

Combine BookStack-compatible lexical search with optional semantic vector embeddings (Reciprocal Rank Fusion) and permission-filtered near-duplicate detection across PostgreSQL (`pgvector`), SQLite, MySQL, and MariaDB.

> **No in-product LLM:** OxShelf intentionally does **not** ship a built-in chat assistant or generative LLM feature. Semantic embeddings are used strictly for opt-in hybrid search ranking and near-duplicate discovery. To connect external AI assistants with per-user OAuth 2.1 permissions and audit attribution, use the [built-in MCP server](mcp-and-api.md#built-in-oauth-21-mcp-server-mcp).

## Default behavior (lexical-only, zero outbound calls)

Out of the box, `EMBEDDINGS_PROVIDER` defaults to `none`:

- OxShelf makes **zero outbound network requests** to any embedding service.
- Lexical search runs over BookStack's permission-filtered `search_terms` index on all four database engines across `/search`, the `Cmd+K` / `Ctrl+K` command palette, `/api/search`, and MCP `search_wiki`.
- All BookStack search filters (`{type:page}`, `[tag=value]`, `{in_name:...}`, `{updated_after:...}`, `{created_by:...}`, `{is_template}`) work identically in both lexical-only and hybrid modes.
- When embeddings are enabled, hybrid RRF ranking applies to `/search`, the `Cmd+K` / `Ctrl+K` command palette, and MCP `search_wiki`; `/api/search` remains BookStack-compatible lexical search (preserving BookStack's flat-page REST API visibility semantics).

## Strict zero-delta permission invariant

Every hybrid search and near-duplicate query enforces a strict non-interference guarantee:

1. OxShelf first evaluates **one authoritative eligible-page candidate relation** matching BookStack's exact permission semantics (role grants, owner exceptions, owner-private drafts, book/chapter/parent-page hierarchy visibility, soft deletion, and explicit search filters).
2. Both lexical scoring and **exact** cosine vector similarity run strictly over that eligible candidate set.
3. **Zero-delta guarantee:** Adding an invisible page with similarity `1.0` to a restricted book or hidden parent page produces **zero change** in visible result IDs, ordering, scores, counts, or pagination across `/search`, `Cmd+K`, MCP `search_wiki`, and `/settings/duplicates`.

## How section chunking and RRF ranking work

- **Heading-section chunking:** Published pages are split by heading section (`#bkmrk-…`) with **symbolic** `{{@id#section}}` includes only (never expanding included content from other pages into a page's embedding chunks).
- **Versioned chunks:** Chunks are stored in `oxshelf_page_embeddings` keyed by `(page_id, chunk_index)` along with `(content_revision, model, dimensions, content_hash)`. Background embedding jobs verify the current revision and content hash under lock and discard stale jobs automatically if a page was updated or deleted before execution.
- **Page-level Reciprocal Rank Fusion (RRF):** Matching section chunks collapse to the best-matching section per page **before** fusing lexical rank `r_lex` and vector rank `r_vec` via `1 / (60 + r_lex) + 1 / (60 + r_vec)`. Search results link directly to the matching `#heading` anchor when a specific section drove the match.
- **Graceful degradation:** If the embedding provider times out, returns an error, or is disabled, searches automatically fall back to pure lexical ranking without failing the user request.

## Database storage and PostgreSQL `pgvector`

OxShelf stores portable float32 vectors in `oxshelf_page_embeddings` on **all four database engines** (PostgreSQL, SQLite, MySQL 8.0+, and MariaDB 10.6+):

- **PostgreSQL with `pgvector`:** When the `vector` extension is installed in your PostgreSQL database, `oxshelf migrate` automatically maintains a dedicated `oxshelf_page_embeddings_pgv` mirror table synced from `oxshelf_page_embeddings` under the domain lock and runs exact cosine scoring in PostgreSQL over the eligible candidate IDs.
- **PostgreSQL without `pgvector`, SQLite, MySQL, and MariaDB:** OxShelf streams eligible page chunks in bounded batches and computes exact cosine similarity in Rust — no database extension is required.

To install `pgvector` on PostgreSQL before running `oxshelf migrate`:

```sql
CREATE EXTENSION IF NOT EXISTS vector;
```

## Enabling semantic embeddings

Embeddings have a **dedicated egress policy** that never widens BookStack's webhook `ALLOWED_SSR_HOSTS` or `OXSHELF_ALLOW_INTERNAL_SSR` settings:

- `EMBEDDINGS_ENDPOINT` requires `https://` at startup unless `EMBEDDINGS_ALLOW_INSECURE_HTTP=true` is set for trusted local/private services.
- At request time, private, loopback, link-local, and CGNAT IPs are blocked via DNS-pinned `SsrUrlValidator` unless you explicitly opt in with `EMBEDDINGS_ALLOW_INTERNAL=true` (for local Ollama or private network hosts).
- Outbound embedding HTTP calls **never follow redirects**, cap response bodies at **4 MiB**, cap vector dimensions at **4096**, and hold `EMBEDDINGS_API_KEY` in a zeroizing secret wrapper redacted from `Debug` logs.

### Option A: Local Ollama (self-hosted, zero external APIs)

Run a local embedding model such as `nomic-embed-text` or `bge-m3` via Ollama on loopback:

```sh
ollama pull nomic-embed-text
```

Configure `.env`:

```dotenv
EMBEDDINGS_PROVIDER=ollama
EMBEDDINGS_ENDPOINT=http://127.0.0.1:11434/api/embed
EMBEDDINGS_MODEL=nomic-embed-text
EMBEDDINGS_ALLOW_INTERNAL=true
EMBEDDINGS_ALLOW_INSECURE_HTTP=true
EMBEDDINGS_TIMEOUT_SECS=15
EMBEDDINGS_MIN_SIMILARITY=0.25
```

### Option B: OpenAI-compatible `/v1/embeddings` endpoint

```dotenv
EMBEDDINGS_PROVIDER=openai_compatible
EMBEDDINGS_ENDPOINT=https://embeddings.example.test/v1/embeddings
EMBEDDINGS_MODEL=text-embedding-3-small
EMBEDDINGS_API_KEY=<provider-api-key>
EMBEDDINGS_DIMENSIONS=1536
EMBEDDINGS_TIMEOUT_SECS=15
EMBEDDINGS_MIN_SIMILARITY=0.25
```

### Configuration reference

| Key | Default | Notes |
| --- | --- | --- |
| `EMBEDDINGS_PROVIDER` | `none` | `none` (also `false`/`off`), `openai_compatible` (`openai-compatible`), or `ollama`. |
| `EMBEDDINGS_ENDPOINT` | unset | Required when enabled. `https://` unless `EMBEDDINGS_ALLOW_INSECURE_HTTP=true`; rejects userinfo, fragments, and control characters. |
| `EMBEDDINGS_MODEL` | unset | Required when enabled (1–128 UTF-8 bytes, no control characters). |
| `EMBEDDINGS_API_KEY` | unset | Optional Bearer token sent to the configured endpoint origin only (never across redirects; redacted in `Debug`). |
| `EMBEDDINGS_DIMENSIONS` | provider default | Optional positive integer `1..=4096` (`0` or unset uses the model's native dimension). |
| `EMBEDDINGS_ALLOW_INTERNAL` | `false` | Permits loopback/private/link-local/CGNAT IPs for `EMBEDDINGS_ENDPOINT` without widening webhook SSRF rules. |
| `EMBEDDINGS_ALLOW_INSECURE_HTTP` | `false` | Permits plain `http://` for `EMBEDDINGS_ENDPOINT` (intended for loopback/private tunnels). |
| `EMBEDDINGS_TIMEOUT_SECS` | `15` | Per-request timeout in seconds (`1..=120`). |
| `EMBEDDINGS_MIN_SIMILARITY` | `0.25` | Minimum cosine similarity threshold (`0.0..=1.0`) for semantic matches. |

## Backfilling and reindexing embeddings

Whenever you enable embeddings on an existing wiki or switch `EMBEDDINGS_MODEL` / `EMBEDDINGS_DIMENSIONS`, run the CLI backfill:

```sh
oxshelf search:reindex-embeddings --batch-size=64 --json
```

Pass `-f` (`--force`) to re-embed every published page even if its stored `(model, dimensions, content_hash)` already matches. You can also trigger a workspace-wide background reindex from `/settings/duplicates` (requires `settings-manage`); confirmation messages omit total workspace page counts so hidden pages are never disclosed.

## Near-duplicate detection (`/settings/duplicates`)

Administrators with `settings-manage` can inspect `/settings/duplicates` to spot overlapping or duplicated documentation across a selected book or the visible workspace:

- Results compare only pages **currently visible** to the viewing administrator (obeying book, chapter, and sub-page hierarchy restrictions).
- Works with embeddings enabled for semantic similarity pairs, keeping candidate scans bounded so large wikis remain responsive.

## Next

- [Configuration](configuration.md) — full `.env` validation rules.
- [CLI and operations](cli-and-operations.md) — `search:reindex-embeddings` and maintenance jobs.
- [MCP and REST API](mcp-and-api.md) — `search_wiki` and `/api/search`.
