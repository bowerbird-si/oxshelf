# 0017 — One-way mirror of a Markdown folder

Date: 2026-12-19
Status: Accepted
Linear: GIN-5572 (first slice of GIN-5058)

## Context

Teams often keep documentation as a folder of Markdown files in a Git repository and want to read it in a
wiki: navigation, search, backlinks, permissions and the MCP server. OxShelf has no way to take in such a
folder. Two-way Git sync (GIN-5058) is deferred; it needs credentials, Git operations, webhooks and
conflict handling.

This decision covers the smaller first slice: an operator command that mirrors a local folder into one book,
one way. The files are the source of truth. Keeping the folder current (for example `git pull` on a timer)
stays outside OxShelf.

## Decision

### 1. Command and lifecycle

```
oxshelf mirror:markdown <folder> --book=<slug> [--user=<email>] [--id-key=<key>]
                        [--files-url=<url>] [--images-url=<url>] [--dry-run] [--json]
oxshelf mirror:detach --book=<slug>
```

- The target book must already exist. The operator creates it in the web UI and sets its permissions
  first, so mirrored content is never visible under default permissions, not even for one run.
- The first run claims the book. The book must then hold no chapters or pages, published or draft, so the
  mirror never takes over content someone wrote. A claimed book is recorded in `oxshelf_mirrors`.
- The book itself stays the operator's: name, description, cover, shelves, permissions and deletion.
  The mirror owns the chapters and pages it creates, and nothing else.
- Writes run as `--user` (default: the first administrator, as other maintenance commands do). Normal
  permission checks apply to that user; activity and revisions are attributed to it. Each revision summary
  is `Mirrored from <path>`.
- `--id-key` (default `id`) is stored on the first run. A later run with a different key is a usage error,
  because changing it would re-identify every page.
- `mirror:detach` deletes the mirror's records for the book. Its pages and chapters become ordinary,
  editable content. Nothing else changes.
- No Git operation, no shell command, no network request. The command reads the folder and writes the
  database.

### 2. Reading the folder

- The folder is resolved to its real path once. The walk never follows a symbolic link: a link to a file
  or a folder is skipped and listed in the report. Each file is opened, checked to be a regular file whose
  real path lies inside the root, and read once into memory through a bounded read.
- Pages are regular files whose name ends in `.md` (any case). Entries whose name starts with `.` are
  ignored (`.git`, `.github`). Other regular files are not mirrored but are indexed as link targets.
- Names that are not valid UTF-8 are skipped and listed in the report.
- Limits, each a run error rather than a skip: 2 MiB per Markdown file (the Markdown renderer's limit),
  10,000 Markdown files, 256 MiB of Markdown in total, 64 KiB of front matter, 1,024 bytes of relative
  path, and a folder depth that fits the 16-level sub-page limit (17 folder levels).

### 3. Page identity and change detection

- A page's identity is `id:<value>` when its front matter has the identity key (a string or integer,
  1–200 bytes, no control characters), otherwise `path:<relative path>`. Two files with the same id are a
  run error.
- An existing mirrored page is matched to a file in this order, each record used at most once: the same
  identity; then the same recorded relative path (a file gained or lost its id); then, among records left
  unmatched and files left unmatched, the same SHA-256 of the file bytes when that pairing is unique (a file
  renamed or moved without an id). A renamed and edited file without an id is a removal and a creation.
- Each record keeps the SHA-256 of the source bytes and of the generated page (name, HTML, tags, status,
  front matter) plus the page's revision count after the mirror's last write. A page is rewritten only when
  the generated hash or the revision count differs. Placement (chapter, parent page, order) is compared with
  the live rows and changed only when it differs. A second run over unchanged files therefore writes
  nothing: no revision, no activity, no row update.

### 4. Folder to hierarchy

The folder becomes one book, so every relative link between its files can resolve.

| Folder content | Becomes |
| --- | --- |
| The folder itself | The target book |
| A Markdown file in the folder | A page in the book |
| A first-level subfolder | A chapter |
| A Markdown file in a first-level subfolder | A page in that chapter |
| A deeper subfolder | A folder page in its parent's place: its `README.md` when present, otherwise a generated page that lists the folder's entries |
| A Markdown file in a deeper subfolder | A sub-page of that folder's page |
| `README.md` in the folder or a first-level subfolder | A normal page, placed first |
| A subfolder with no Markdown file anywhere below it | Nothing (its files stay link targets) |

- `README.md` is matched without regard to case.
- A chapter's name is its folder README's title (see 5), otherwise the folder name. Its description is the
  README's `description` front matter value when it is a string, otherwise empty.
- Order inside each container: the README first, then subfolders, then files, each in natural name order
  (`2-setup` before `10-deploy`). The mirror sets priorities to that order.
- A four-level tree gives chapter → folder page → sub-page → sub-page, far inside the 16-level limit.

### 5. Front matter and names

- Front matter is a YAML mapping between a first line `---` and the next line that is `---` or `...`; a
  leading byte-order mark is allowed. It is removed from the body. YAML is parsed by
  `laravel-rust-yaml-core` with its alias, depth and size limits, behind one internal function. A sequence
  or scalar at the top level, a tagged value or invalid YAML is a run error naming the file.
- `title` (a string) becomes the page name. Without it, the text of a leading level-1 heading is the name;
  without that, the file name without `.md`. A leading level-1 heading whose text equals the page name is
  dropped from the body, so the name is not shown twice.
- `tags`: a sequence of strings (tag names) or a mapping (tag name to value). At most 50.
- `status` maps to the workflow status, ignoring case and surrounding spaces:

  | Front matter value | Workflow status |
  | --- | --- |
  | `verified`, `approved`, `current` | Verified |
  | `in_review`, `in-review`, `in review`, `review` | In review |
  | `outdated`, `stale`, `deprecated` | Outdated |
  | `draft`, `wip` | Draft (an editorial label; the page stays published) |

  Any other value sets no status, stays in the front matter column and is listed as a warning.
- Every other key, including the identity key and `description`, goes into the page's front matter column
  after conversion to JSON (dates and times as ISO 8601 strings, non-string keys as strings). It must pass
  `validate_frontmatter`; otherwise the run fails naming the file.

### 6. Rendering and storage

- The body is rendered by the same Markdown dialect as OxShelf's Markdown editor (CommonMark, tables, task
  lists, strikethrough, raw HTML), then transformed (sections 7 and 8), then sanitized by the wiki HTML
  purifier. The purifier always runs for mirrored pages, whatever the content filtering setting.
- The purifier limits one call to 1 MiB and 8,192 nodes. The mirror purifies the rendered body in chunks
  of whole top-level blocks, so pages up to the 2 MiB source limit are stored complete. A single block
  over the purifier's limits is a run error naming the file. The web reader gets the same chunked fallback
  the REST API already uses for stored HTML over the limit.
- Mirrored pages are stored as HTML pages: the page's `markdown` column stays empty. Every read path (reader,
  REST API, MCP, exports, search, references) then sees the same rewritten links and heading IDs. The file
  stays the Markdown source.
- Fenced `mermaid` blocks render as `<pre><code class="language-mermaid">`, which the reader draws. A test
  proves the class survives the purifier and a browser test proves the diagrams are drawn.

### 7. Heading IDs and anchors

- Each heading gets the ID GitHub would give it: the github-slugger rules (lowercase; remove characters that
  are not letters, numbers, marks, connector punctuation, spaces or hyphens; each space becomes `-`; a
  repeated slug gets `-1`, `-2`, … as github-slugger counts them) applied to the heading's text.
- The purifier only keeps IDs that start with an ASCII letter and use `A-Z a-z 0-9 _ - : .`. A slug that
  does not fit (it starts with a digit, or has non-ASCII letters) is stored as `h-` followed by an escaped
  form: characters outside `a-z 0-9 _ -` become `.` and the lowercase hex of their UTF-8 bytes
  (`Über uns` → slug `über-uns` → ID `h-.c3.bcber-uns`). A clash with another ID in the page gets a numeric
  suffix.
- A heading that already has an `id` in raw HTML keeps it. A raw `<a id="…">` or `<a name="…">` anchor
  (which the purifier would strip) becomes `<span id="…">` before purification.
- Each page keeps an anchor map: written fragment (GitHub slug, or raw anchor name) to stored ID. Links use
  the map (section 8), so a `#fragment` written the GitHub way lands on the heading.

### 8. Links

All `a[href]` and `img[src]` in the rendered body are examined, which covers inline links, reference links,
autolinks and raw HTML.

| Link | Result |
| --- | --- |
| Has a scheme (`https:`, `mailto:`) or starts with `//` | Unchanged (the purifier still filters schemes) |
| `#fragment` | The same page's anchor map; unknown fragments stay and are reported as `anchor` |
| Relative, to a mirrored Markdown file | `{APP_URL}/link/{page id}` plus the mapped fragment. An unknown fragment is dropped (the link lands at the top of the page) and reported as `anchor` |
| Relative, to a folder with a README page or folder page | That page; a first-level folder without a README links to its chapter |
| Relative, to another file inside the folder | With `--files-url`: that URL joined with the path (images use `--images-url`, which defaults to `--files-url`). Without: unresolved `unmirrored` |
| Relative, leaving the folder | With the matching base URL: joined by URL resolution. Without: unresolved `outside` |
| Relative, to nothing | Unresolved `missing` |
| Relative, to a skipped file (symbolic link, hidden, not UTF-8) | Unresolved `skipped` |

- Paths are percent-decoded and normalized (`.`, `..`) against the linking file's folder, without touching
  the filesystem; the walk's index answers whether a target exists. A query string is kept for files URLs.
- An unresolved link keeps its text and loses its `href`; an unresolved image is replaced by its alt text.
  Nothing points at a wrong page.
- Permalinks (`/link/{id}`) keep a page's links stable when another page is renamed. They are built from
  `APP_URL`, so the cross-link parser records them as references and backlinks work. Changing `APP_URL`
  changes the generated pages, and the next run rewrites them.
- `--files-url` and `--images-url` must be absolute `http` or `https` URLs ending in `/`, without user
  information. The page header's "mirrored from" note links to `--files-url` joined with the file's path.

### 9. Read-only mirrored content

- A new `DomainError::MirroredReadOnly { source_path }` (the enum is `#[non_exhaustive]`, so this is
  additive) with the message: "This page is mirrored from `<path>` and is read-only. Change the file and run
  the mirror again." (chapters say "chapter").
- The check sits in the permission layer every write goes through, before any administrator shortcut:
  - mirrored pages refuse updates, drafts, deletion, moves, re-parenting, sorting, revision restore and
    deletion, workflow status, front matter, tags, template flag, attachments and image uploads;
  - mirrored chapters refuse updates, deletion, moves and new pages;
  - a claimed book refuses new pages and chapters and moves into it;
  - comments, favourites, watches and entity permissions stay available.
- Only the mirror can write, through a crate-private flag on its own repository handle; no public API
  can set it.
- Web: the page shows "Mirrored from `<path>`" (a link when `--files-url` was given) and no edit, move or
  delete actions; a write request is refused with the message. REST API: HTTP 409 with the message in
  BookStack's error shape. MCP: a tool error with the message. 409 because the caller may hold the
  permission; the page's state refuses the write, and 403 keeps meaning "permission".

### 10. Plan, apply and report

- Every run first builds a plan in memory: scan, parse, render, match, and compare with the database. Any
  file error stops the run before a write, listing every error found, with a non-zero exit.
- `--dry-run` prints the plan and writes nothing. It needs the claimed (or claimable) book.
- Applying takes a lease on the mirror's row (a token and expiry), so two runs never interleave; the plan
  is checked again under the lease. Pages to create are first inserted as drafts so every page has an ID
  before any content is written; then content is published (one revision per new page), placement is
  updated, and removed files go to the recycle bin (children moved first, empty chapters last). Each step
  is its own transaction, and each record is written with its step. A failure stops the run, reports what
  was applied, and exits 1; the next run converges.
- The report, as text or `--json`, lists pages and chapters created, updated, moved, removed and unchanged;
  links rewritten to pages and to files URLs; every unresolved link (file, link as written, kind); and
  warnings (skipped entries, unknown status values). Exit codes: 0 success (with or without unresolved
  links), 1 file, database or I/O error, 2 usage error.

### 11. Schema

One additive ledger batch, `2026_12_19_000001_create_markdown_mirror_tables`, on SQLite, PostgreSQL,
MySQL and MariaDB, with exact-byte collations for keys and paths:

- `oxshelf_mirrors`: `id`, `book_id` (unique), `id_key`, `lease_token`, `lease_expires_at`, timestamps.
- `oxshelf_mirror_entries`: `mirror_id`, `identity`, `entity_type`, `entity_id`, `source_path`,
  `source_url`, `source_hash`, `output_hash`, `revision_count`, timestamps. Primary key
  `(mirror_id, identity)`; unique `(entity_type, entity_id)`; cascade delete with the mirror.

`oxshelf migrate-db` copies and verifies both tables.

### 12. Out of scope

Two-way sync, Git operations, credentials, webhooks or any trigger inside OxShelf, uploading images or
files into OxShelf's media storage, a custom sort key in front matter, and mirroring several folders into
one book. These stay with GIN-5058 or later work.

## Consequences

- An operator can serve a folder of Markdown as a read-only book and keep it current with a timer.
- Links between files survive renames of pages in OxShelf; links to anything else are never silently
  broken, and the report lists them.
- Mirrored pages cannot drift from their files through OxShelf. Detaching the mirror is the way to make
  them editable.
- Files without an identity key lose page continuity when renamed and edited in the same change; the
  docs recommend an `id` for pages that others link to from outside.
