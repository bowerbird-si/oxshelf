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
                        [--files-url=<url>] [--images-url=<url>] [--allow-restricted-removal]
                        [--dry-run] [--json]
oxshelf mirror:detach --book=<slug>
```

- The target book must already exist. The operator creates it in the web UI and sets its permissions
  first, so mirrored content is never visible under default permissions, not even for one run.
- The first run claims the book, also when the folder holds no Markdown file. Under the domain lock, in
  the same transaction that writes the first content, the book must hold no chapters or pages (published, draft or in the recycle bin) and have no
  sort rule, so the mirror never takes over content someone wrote. A claimed book is recorded in
  `oxshelf_mirrors`.
- The book itself stays the operator's: name, description, cover, shelves, permissions and deletion. The
  mirror owns the chapters and pages it creates, and nothing else.
- Writes run as `--user` (default: the first administrator, as other maintenance commands do). Normal
  permission checks apply to that user; activity and revisions are attributed to it. Revision summaries
  are `Mirrored from <path>` (truncated to the summary column).
- `--id-key` (default `id`) is stored on the first run. A later run with a different key is a usage error,
  because changing it would re-identify every page.
- `mirror:detach` deletes the mirror's records for the book in one domain transaction. Its pages and
  chapters become ordinary, editable content. Nothing else changes.
- Deleting the book is allowed. While the book is in the recycle bin, the mirror refuses to run and says
  so; restoring the book makes it runnable again; permanently deleting the book deletes the mirror's
  records.
- The command uses the same domain hooks as the web server (search index, references, embedding
  staleness), so search, backlinks and the knowledge graph stay current.
- No Git operation, no shell command, no network request. The command reads the folder and writes the
  database.
- The command needs a Unix platform (it relies on `openat`-style directory handles, section 2); elsewhere
  it exits with a usage error.

### 2. Reading the folder

- The folder is opened once as a directory handle. The walk opens every subfolder and file relative to its
  parent's handle with "no follow" and "directory" flags, so no path component can be a symbolic link, and
  checks the type of every opened handle before use. A symbolic link anywhere is skipped and listed in the
  report. Files are read once, through the opened handle, with a bounded read.
- Pages are regular files whose name ends in `.md` (any case). Entries whose name starts with `.` are
  ignored (`.git`, `.github`). Other regular files are not read; they are indexed as link targets.
- Names that are not valid UTF-8 are skipped and listed in the report.
- Limits, each a run error before any planning: 50,000 directory entries in total, 10,000 Markdown files,
  2 MiB per Markdown file (the Markdown renderer's limit), 256 MiB of Markdown in total, 64 KiB of front
  matter, 1,024 bytes of relative path, a folder depth that fits the 16-level sub-page limit (17 folder
  levels), and 2 MiB of generated HTML per page (the Markdown export's conversion limit). The report lists
  at most 10,000 unresolved links and warnings, then counts the rest.
- An entry that cannot be read (permissions, I/O error, a folder that changes type mid-walk) is a run
  error: a partial listing never plans deletions.

### 3. Identity, matching and change detection

- A Markdown file's identity is `id:<value>` when its front matter has the identity key (a string or
  integer, 1–200 bytes, no control characters), otherwise `path:<relative path>`. Two files with the same
  id are a run error.
- A first-level folder's chapter is `chapter:<folder path>`. A deeper folder's page is its `README.md`'s
  identity when the folder has one, otherwise `folder:<folder path>` (a generated index page).
- Existing records are matched to the folder's items in rounds; each record and item is used at most once,
  and exact matches are reserved before any fallback:
  1. The same identity.
  2. Gaining or losing an id: a `path:` record whose path is now a file with an id, or an `id:` record
     whose last recorded path is now a file without an id.
  3. A README appearing or disappearing in a deeper folder: a `folder:` record and a new README in that
     folder, or a README record and a new `folder:` page for the README's old folder.
  4. Renames without an id: among unmatched `path:` records and unmatched id-less files, the same SHA-256
     of the file bytes, only when the pairing is unique both ways.
  5. Renamed folders: an unmatched `chapter:` or `folder:` record continues as a new chapter or generated
     folder page when more than half of the new folder's matched Markdown files were, before this run,
     inside that record's folder, and that pairing is unique both ways. The chapter or page keeps its ID,
     so permissions set on it stay.
  Everything left over is created or removed. A file renamed and edited in the same change without an id
  is a removal and a creation.
- Two `README.md` names in one folder that differ only in case are a run error. Natural name order ties are
  broken by the exact name bytes.
- Change detection compares the generated values with the live rows, field by field: name, HTML, tags,
  workflow status, front matter, placement (book, chapter, parent page, priority), and the mirror record's
  source path and URL. Only differing fields are written:
  - a different name or HTML publishes a new revision (with activity);
  - different tags, status or front matter are written without a revision;
  - a different placement is a move or a priority update;
  - a different source path or URL updates only the mirror record.
  A run over unchanged files therefore writes nothing: no revision, activity, index or row update. A page
  changed behind the mirror's back (for example by `bookstack:update-url`) is put back.
- Each record keeps the SHA-256 of its file's bytes, for rename detection only.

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
- Only `README.md` stands for its folder; `index.md` is an ordinary page. Git hosts show `README.md` as a
  folder's page, and documentation tools disagree about which name wins when a folder has both. A later
  option can name other index files.
- A chapter's name is its folder README's name (section 5) when it has one, otherwise the folder name. Its
  description is the README's `description` front matter value when that is a string, otherwise empty.
- A generated folder page is named after the folder and lists links to its entries in order.
- Order inside each container: the README first, then subfolders, then files, each in natural name order
  (`2-setup` before `10-deploy`). The mirror sets priorities to that order.
- A four-level tree gives chapter → folder page → sub-page → sub-page, far inside the 16-level limit.

### 5. Front matter and names

- Front matter is a YAML mapping between a first line `---` and the next line that is `---` or `...`; a
  leading byte-order mark is allowed. An unclosed block is not front matter. The block is removed from the
  body. YAML is parsed by `laravel-rust-yaml-core` with its alias, depth and size limits and date-time
  parsing on, behind one internal function. A sequence or scalar at the top level, a custom tag (`!name`),
  a `!php/…` tag, a value JSON cannot hold (such as `!!binary` bytes that are not UTF-8) or invalid YAML is
  a run error naming the file. The standard YAML tags (`!!str`, `!!int`, `!!float`, `!!bool`, `!!null`,
  `!!binary` and the bare `!`) are read as the plain value they name: the parser resolves them before the
  mirror sees the value, so `!!str 12` is the text `12`.
- `title` (a string) becomes the page name. Without it, the text of a leading level-1 heading is the name;
  without that, the file name without `.md`. A leading level-1 heading whose text equals the page name is
  removed from the body after heading IDs are assigned (section 7).
- `tags`: a sequence of strings (tag names) or a mapping (tag name to value). At most 50.
- Names, tag names and tag values are normalized as OxShelf normalizes them and must fit their 191-character
  columns; a longer value is a run error naming the file.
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

### 6. Rendering, sanitizing and storage

- The body is rendered by the same Markdown dialect as OxShelf's Markdown editor (CommonMark, tables, task
  lists, strikethrough, raw HTML), then transformed (sections 7 and 8), then sanitized by the wiki HTML
  purifier. The purifier always runs for mirrored pages, whatever the content filtering setting. The mirror
  then saves the page through the ordinary save path, which sanitizes it again when content filtering is on
  (the default). Each pass sanitizes the whole page; when one removes the last transport marker, the next runs
  in the other mode and can spell void elements differently (package issue #57).
- The purifier sanitizes a page in one call and limits that call: 1 MiB, 8,192 nodes, and further limits on
  tokens, attributes, nesting depth and output size. A page over any of them is refused, as in 0.3, on every
  write path that sanitizes: the mirror always, other writes when content filtering is on (the default; with
  filtering off, OxShelf stores HTML as given, as 0.3 does). For a mirrored page that is a run error naming
  the file, its size in bytes, its approximate node count and the two limits; the node count is approximate
  because the purifier keeps its own count private and the mirror parses the page itself. The planner gathers
  the errors of every file in a phase before it stops, so one `--dry-run` lists every page that is over the
  limits as rendered; a page that goes over only when its links are rewritten, a later phase, is listed once
  the earlier errors are fixed ([#63](https://github.com/bowerbird-si/oxshelf/issues/63)). In transport mode
  (below) the purifier receives the HTML as the transport rewrite serializes it, where a non-breaking space is
  `&nbsp;`, six bytes instead of two; the mirror reports the bytes it generated, so a page refused only for
  that reason is reported as meeting another limit. The node limit counts parser nodes, three of them the
  purifier's own, so a `<pre>` holding 8,188 line breaks is accepted and one holding 8,189 is refused. Tests
  cover both sides of those boundaries (that `<pre>`, and 1,048,576 and 1,048,577 bytes) and pages inside both
  that meet another limit; the other limits are tested on the refusing side only.
- Sanitizing large pages in parts was built and reviewed for this release and left out of it: four review
  rounds found faults in how the parts were joined, the last two after the design had been tightened. Package
  issue [#58](https://github.com/bowerbird-si/oxshelf/issues/58) tracks it, with the requirements those rounds
  produced, for its own design and review.
- Reads sanitize as 0.3.2 does: one purifier call, through `ContentOptions::prepare` or
  `ContentOptions::sanitize_for_read`, which never writes. A stored page can still be over the limits when it
  is read: link rewrites after a rename store without a size check, as in 0.3, and the serialization the
  purifier measures can be longer than the stored bytes. Such a page reads as in 0.3.2: the page view, its
  headings, page includes and the HTML and plain-text exports return an error (the knowledge graph's own view
  reads link metadata and still answers); the REST page read returns it sanitized in parts with the splitter
  0.3 uses for large include sources; the Markdown export converts the stored HTML. Showing such pages in
  parts on every surface was built for this release and left out of it, because no test showed the split
  output stable for every position the splitter can choose. Package issue
  [#61](https://github.com/bowerbird-si/oxshelf/issues/61) tracks both the rewrite and the display. Tests pin
  the 0.3.2 behaviour.
- Pages are stored as 0.3.1 stores them, with one exception: the line-feed fix below.
- Transport and ordinary spelling. Pages with a checkbox, a diagram or a `data-oxshelf-` attribute are
  sanitized in transport mode, which writes void elements without a slash (`<br>`); other pages get the
  purifier's own form (`<br />`). The mode is chosen from the HTML before sanitizing, so when sanitizing
  removes the last marker, or entity decoding creates one, the write and later reads can spell the page
  differently. The tree is the same. This is 0.3.1 behaviour and stays: sanitizing once more in the new
  mode was tried and withdrawn, because it changed what 0.3.1 accepts and how it reads. A fix that
  switches modes in neither direction is tracked as package issue #57.
- Transport mode puts back the line feed that HTML parsing drops straight after `<pre>` and `<listing>`, so
  blank lines at the start of a code block survive saving: the stored HTML and the HTML that REST and MCP
  return keep them. Display paths that parse and serialize the page again (the reader's heading projection,
  the knowledge graph, page includes) drop the first one because they do not write it back. That is 0.3
  behaviour, tracked as [#60](https://github.com/bowerbird-si/oxshelf/issues/60). The mirror's own
  serializations put it back.
- Pages stored by 0.3.1, each case with a test:
  - line feeds: a stored page with a checkbox, diagram or `data-oxshelf-` attribute reads with the same
    text and tree; blank lines that a 0.3.1 save had already dropped stay lost, and a single line feed
    that the parser ignores may not be spelled out again;
  - spelling: as in 0.3.1.
- Mirrored pages are stored as HTML pages: the page's `markdown` column stays empty, so every read path sees
  the same rewritten links and heading IDs. Consequences, documented in the guide:
  - REST and MCP page reads return the HTML and an empty `markdown` field;
  - the Markdown export converts the HTML, as for any HTML page (hence the 2 MiB generated-HTML limit);
  - ZIP exports carry the HTML;
  - after `mirror:detach`, editing a page opens it as an HTML page in the block editor.
- Fenced `mermaid` blocks render as `<pre><code class="language-mermaid">`, which the reader draws through
  its bundled, sanitizing Mermaid runtime. Tests prove the class survives the purifier, and a browser test
  proves flowchart, sequence, state, `xychart-beta`, Gantt, ER and timeline diagrams are drawn.

### 7. Heading IDs and anchors

- Each heading's GitHub ID is computed with the github-slugger rules (lowercase; remove characters that are
  not letters, numbers, marks, connector punctuation, spaces or hyphens; each space becomes `-`; a repeated
  slug gets `-1`, `-2`, … as github-slugger counts them) over the heading's text, for every heading in
  document order, before any heading is removed. Test vectors are generated from github-slugger 2.0.0 and
  committed with the command that produced them.
- The purifier keeps only IDs that start with an ASCII letter and use `A-Z a-z 0-9 _ - : .`. An ID that does
  not fit (it starts with a digit, or has non-ASCII letters) is stored as `h-` followed by an escaped form:
  characters outside `a-z 0-9 _ -` become `.` and the lowercase hex of their UTF-8 bytes (`Über uns` → slug
  `über-uns` → ID `h-.c3.bcber-uns`). The same encoding applies to IDs from raw HTML.
- Precedence: IDs present in raw HTML (on headings or other elements) are reserved first, in document order.
  A raw `<a id="…">` or `<a name="…">` anchor, which the purifier would strip, becomes `<span id="…">`
  (with the anchor's link, if any, kept after it). Heading IDs are then assigned; an encoded heading ID that
  clashes with a reserved or earlier ID gets the next free numeric suffix.
- The removed title heading leaves an empty `<span>` with its ID at the top of the body, so its fragment
  still lands.
- Fragments resolve against the IDs that survive purification, not the raw input: a raw ID the purifier
  strips (for example on `<em>` or `<li>`) is no anchor, and a link to it is reported as `anchor`.
- Each page keeps an anchor map: written fragment (the GitHub slug, or a raw anchor's name) to stored ID.
  Links use it (section 8), so a `#fragment` written the GitHub way lands on the heading.
- A browser test checks the final scroll position for a rewritten fragment link under an `APP_URL` with a
  path, for an ordinary click (which the reader routes through Inertia) and for a new tab.

### 8. Links

All `a[href]` and `img[src]` in the rendered body are examined, which covers inline links, reference links,
autolinks and raw HTML. Each value is split into path, query and fragment before decoding; each path
segment is percent-decoded once.

| Link | Result |
| --- | --- |
| Has a scheme (`https:`, `mailto:`) or starts with `//` | Unchanged (the purifier still filters schemes) |
| `#fragment` only | The same page's anchor map; an unknown fragment stays and is reported as `anchor` |
| Starts with `/` (relative to a repository root the mirror cannot know) | Unresolved `root-relative` |
| Query only (`?…`), or a decoded segment holding `/`, `\` or NUL | Unresolved `invalid` |
| A link to a mirrored Markdown file | `{APP_URL}/link/{page id}` plus the mapped fragment. A query is dropped and reported as `query`; an unknown fragment is dropped (the link lands at the top of the page) and reported as `anchor` |
| A link to a folder with a README page or folder page | That page, same fragment rules |
| A link to a first-level folder without a README | The chapter's URL; a fragment is dropped and reported as `anchor` |
| An image to a mirrored Markdown file or a folder | Unresolved `unmirrored` |
| A link or image to another file inside the folder | With `--files-url` (images: `--images-url`, defaulting to `--files-url`): the base URL plus the re-encoded path, query and fragment kept. Without: unresolved `unmirrored` |
| Leaving the folder | With the matching base URL: joined by URL resolution, kept only when the result has the base's origin. Otherwise unresolved `outside` |
| To nothing | Unresolved `missing` |
| To a skipped entry (symbolic link, hidden, not UTF-8) | Unresolved `skipped` |

- Paths are normalized (`.`, `..`) against the linking file's folder without touching the filesystem; the
  walk's index answers whether a target exists.
- An unresolved link keeps its text and loses its `href`; an unresolved image is replaced by its alt text.
  Nothing points at a wrong page.
- Permalinks (`/link/{id}`) keep a page's links stable when another page is renamed. They are built from
  `APP_URL`, including a path mount, so the cross-link parser records them as references and backlinks
  work. Changing `APP_URL` changes the generated pages, and the next run rewrites them.
- `--files-url` and `--images-url` must be absolute `http` or `https` URLs ending in `/`, without user
  information, query or fragment. The "mirrored from" note links to `--files-url` plus the file's path.

### 9. Read-only mirrored content

- A new `DomainError::MirroredReadOnly { source_path }` (the enum is `#[non_exhaustive]`, so this is
  additive) with the message: "This page is mirrored from `<path>` and is read-only. Change the file and run
  the mirror again." (chapters and the book say "chapter" and "book").
- The check runs inside each mutation's transaction, after its ordinary authorization, so a caller without
  the permission still gets "forbidden" or "not found" and never learns the source path. It covers:
  - mirrored pages: content and name updates, drafts and autosaves, publishing, deletion, moves (as source),
    re-parenting, copying into a mirrored container, revision restore and deletion, tags, workflow status,
    front matter, the template flag, and attachments and images (upload, update, delete, transfer);
  - mirrored chapters: updates, deletion, moves, new pages, moves and copies into them;
  - a claimed book: new pages and chapters, moves and copies into it, and assigning a sort rule;
  - sort operations that would reorder mirrored items.
- Still allowed: comments, favourites, watches, entity permissions, the book's own settings, deleting the
  whole book (its cascade does not stop at mirrored pages), and recycle-bin restore and purge. Copying a
  mirrored page or chapter into an ordinary container is allowed too: the source does not change, and the
  copy is ordinary, editable content.
- Only the mirror can write, through a crate-private flag on its own repository handle; no public API can
  set it.
- Web: the page shows "Mirrored from `<path>`" (a link when `--files-url` was given) and no edit, move or
  delete actions; a write request is refused with the message. REST API: HTTP 409 with the message in
  BookStack's error shape. MCP: a tool error with the message (mapped explicitly, not a generic failure).
  409 because the caller may hold the permission; the page's state refuses the write, and 403 keeps
  meaning "permission".
- When a file disappears, the mirror moves its page to the recycle bin and deletes the page's record in the
  same transaction. A restored page is an ordinary, editable page; the mirror leaves it alone. If the file
  comes back, the mirror creates a new page.

### 9a. Permissions on mirrored content

Operators restrict parts of a mirrored book by setting entity permissions on mirrored chapters and pages.
The mirror never writes entity permissions, and reads them only to learn whether an item it would remove
has its own. It must never let a restriction lapse silently:

- Updates, moves and renames keep the page's or chapter's ID, so its own permissions stay. A file moved to
  another folder takes the permissions of its new place, like a page moved in the web UI; that follows the
  author's change.
- New chapters and pages inherit from where they are created, as any new content does.
- Every page and chapter a run creates, changes, moves or removes passes the ordinary permission checks for
  `--user`, also when only its source path changes.
- Fail closed: a run that would remove a chapter or page that has its own entity permissions stops before
  writing, names each one, and exits 1, unless `--allow-restricted-removal` is given. This catches a
  restricted folder that was renamed beyond recognition or removed: when it comes back, its new chapter
  would otherwise start without the restriction. The guide tells operators to move the restriction (or
  restrict the book) first, then rerun with the flag.
- Tests cover a chapter and a page restriction across an unchanged run, a content update, a file rename
  with and without an id, a folder rename, and a removal (refused without the flag).

### 10. Plan, apply and report

- Every run first builds a plan in memory without writing and without the domain lock: scan, parse,
  render, match, and compare with the database. A plan with nothing to do ends the run there once the book
  is claimed, so an unchanged folder never blocks writers; a first run always goes on to claim the book. Pages to be created get symbolic IDs, so the plan (and `--dry-run`) can show links between new
  pages, cycles included. Any file error stops the run here, listing every error found, with exit 1.
- `--dry-run` prints the plan and writes nothing.
- Applying happens in one domain transaction: under the lock the mirror reads the live state again (the
  claim included) and plans again if it differs from the state the first plan was built on. The book is
  looked up by its slug again: if it was renamed after the first plan and an empty book took over the
  slug, the run plans for that book and claims it, as a run started after the rename would. A renamed
  mirrored book is out of reach of later runs; it keeps its pages and its claim until detached. Then new pages are inserted as drafts so every page has an ID,
  links are resolved to those IDs, content is published (one revision per new page), placement is updated, removed files go to the recycle
  bin (children moved first, empty chapters last), references are refreshed for every page whose outgoing
  links changed once all targets are published, and the transaction commits. An empty plan commits
  nothing. Any failure rolls the whole run back: there is no partial state. The run exits 1, or 2 for a
  usage error, such as a book that another key claimed while this run waited for the lock.
- The domain lock serialises runs, `mirror:detach`, book deletion and every other write, with one exception
  carried over from 0.3: on PostgreSQL and MariaDB, `bookstack:clear-activity`, `bookstack:clear-views` and
  `bookstack:clear-revisions` delete rows without it
  ([#59](https://github.com/bowerbird-si/oxshelf/issues/59)). A large first run holds the lock for its
  duration; the guide says to schedule first runs of large folders when writers are quiet.
- A run waits for the lock as other writers do. MariaDB and MySQL give up after 15 seconds and SQLite after
  about 20; PostgreSQL waits until the lock is free. A run that gives up exits 1 with nothing saved, and a
  test pins that.
- Maintenance commands treat a mirrored book like any other: `bookstack:clear-revisions` deletes its
  history, `bookstack:update-url` rewrites stored URLs (the next run puts mirrored pages back, section 3), and
  `bookstack:cleanup-images` removes images that no page or revision uses.
- The report, as text or `--json`, lists pages and chapters created, updated, moved, removed and unchanged;
  links rewritten to pages and to files URLs; unresolved links (file, link as written, kind) and warnings
  (skipped entries, unknown status values, dropped queries), up to 10,000 of each with a count of the
  rest. The report is written after the commit. Exit codes: 0 done (with or without unresolved links),
  1 failed with nothing saved (file, database or I/O error, refused page, unwritable preview), 2 usage
  error, 3 the run finished but the report could not be written. The message for 3 says what holds: the
  changes were saved, the book already matched the folder, or the book is detached.

### 11. Schema

One additive ledger batch, `2026_12_19_000001_create_markdown_mirror_tables`, on SQLite, PostgreSQL,
MySQL and MariaDB, appended after the existing batches on every path (native DDL batches, the MySQL batch
list, a fresh install):

- `oxshelf_mirrors`: `id`, `book_id` (unique), `id_key`, timestamps.
- `oxshelf_mirror_entries`: `mirror_id`, `identity_hash` (SHA-256 of the identity, 64 hex characters,
  exact-byte collation), `identity` (text), `entity_type`, `entity_id`, `source_path` (text), `source_url`
  (text, nullable), `source_hash` (64 lowercase hex characters; null for chapters and generated folder pages,
  which have no file of their own), timestamps. Primary key `(mirror_id, identity_hash)`,
  which fits MySQL's index budget; unique `(entity_type, entity_id)`; cascade delete with the mirror.

`oxshelf migrate-db` recognises sources from before and after this batch, copies both tables and verifies
them. Permanently deleting a claimed book deletes its mirror.

### 12. Out of scope

Two-way sync, Git operations, credentials, webhooks or any trigger inside OxShelf, uploading images or
files into OxShelf's media storage, a custom sort key in front matter, keeping a page's Markdown source in
OxShelf, and mirroring several folders into one book. These stay with GIN-5058 or later work.

## Consequences

- An operator can serve a folder of Markdown as a read-only book and keep it current with a timer.
- Links between files survive renames of pages in OxShelf; links to anything else are never silently
  broken, and the report lists them.
- Mirrored pages cannot drift from their files through OxShelf. Detaching the mirror is the way to make
  them editable.
- One folder is one book. Links between two separately mirrored folders cannot resolve, so a documentation
  tree with several sections is mirrored as one book with its sections as chapters.
- Pages above the purifier's per-call limits become readable everywhere, mirrored or not.
- Files without an identity key lose page continuity when renamed and edited in the same change; the guide
  recommends an `id` for pages that others link to from outside.
- A large first run briefly blocks other writers.
