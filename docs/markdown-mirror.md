# Markdown folder mirror

Serve a folder of Markdown files as a read-only book, and keep it current by running one command again.

`oxshelf mirror:markdown` reads a local folder and makes one book match it: pages, chapters, names, tags,
links between files and heading anchors. The files stay the source of truth. Mirrored pages show where they
come from and cannot be edited in OxShelf; to change a page, change its file and run the mirror again.

OxShelf runs no Git command and makes no network request for this. A typical setup keeps a Git checkout
on the server, updates it and runs the mirror on a timer ([recipe](#keep-the-book-current-with-a-timer)).

## Mirror a folder for the first time

1. Create an empty book in the web UI and set its permissions. New pages inherit the book's permissions,
   so restrict the book before the first run, not after it.
2. Preview the run. `--dry-run` reads and checks the folder, shows what the run would do, and writes
   nothing. The preview needs view access to the book, and update access before the book's first run.
   Permissions on the pages and chapters the run would change are checked only when a run applies, so a
   preview can succeed where the run is then refused:

   ```shellscript
   oxshelf mirror:markdown /srv/docs/handbook --book=handbook --dry-run
   ```

3. Run it:

   ```shellscript
   oxshelf mirror:markdown /srv/docs/handbook --book=handbook
   ```

The first run claims the book, even when the folder is empty. It refuses a book that already holds pages
or chapters (published, draft or in the recycle bin), or that has a sort rule, so the mirror never takes
over content someone wrote. The claim is on the book, not on the folder: a run from a different folder
with the same `--id-key` takes the book over, and pages whose files are not in that folder go to the
recycle bin.

Run the same command again whenever the folder changes. A run over unchanged files writes nothing: no
revision, no activity, no index update.

### Options

| Option | Meaning |
| --- | --- |
| `<folder>` | The folder to mirror. It becomes the book. |
| `--book=<slug>` | The target book. It must exist. |
| `--user=<email>` | The user the writes are attributed to. Default: the first administrator. Normal permission checks apply to this user. |
| `--id-key=<key>` | The front matter key that holds a page's stable identity. Default `id`. Fixed by the first run; a different key later is a usage error. |
| `--files-url=<url>` | Base URL for links to files that are not Markdown, and for the "Mirrored from" link. |
| `--images-url=<url>` | Base URL for images. Defaults to `--files-url`. |
| `--allow-restricted-removal` | Allow the run to remove chapters or pages that have their own permissions ([details](#permissions)). |
| `--skip-oversized` | Leave pages over the HTML sanitizer limits out of the run and report them instead of stopping the run. |
| `--dry-run` | Plan and report, write nothing. |
| `--json` | Print the report as JSON. |

Base URLs must be absolute `http` or `https` URLs that end in `/`, without user name, query or fragment.

The command needs a Unix system (Linux, macOS, the BSDs): it reads the folder through directory handles so
that no symbolic link can lead it outside. A hard link looks like any other file, so the mirror reads it:
keep hard links to files outside the folder out of a mirrored folder.

## How the folder becomes a book

One folder is one book, so every relative link between its files can resolve.

| In the folder | In the book |
| --- | --- |
| A Markdown file at the top | A page |
| A first-level subfolder | A chapter |
| A Markdown file in a first-level subfolder | A page in that chapter |
| A deeper subfolder | A folder page: its `README.md` when it has one, otherwise a generated page that lists the folder's entries |
| A Markdown file in a deeper subfolder | A sub-page of that folder page |
| `README.md` at the top or in a first-level subfolder | A page, placed first |
| A subfolder with no Markdown file anywhere below it | Nothing; its files stay link targets |

- Pages are files whose name ends in `.md`, in any case. `README.md` is recognised in any case too.
- Only `README.md` stands for its folder. An `index.md` is an ordinary page.
- Entries whose name starts with `.` (`.git`, `.github`) are ignored. Symbolic links and names that are
  not valid UTF-8 are skipped and listed in the report.
- A chapter takes its name from its `README.md` when the folder has one, otherwise from the folder name.
  Its description is the README's `description` front matter value.
- Inside each chapter or folder page the order is: README first, then subfolders, then files, each in
  natural order (`2-setup` before `10-deploy`).

A tree four folders deep becomes chapter → folder page → sub-page → sub-page, well inside OxShelf's
16-level sub-page limit.

The mirror reads the folder exactly as it is on disk, so mirror a checkout, not an export. An export can
leave files out without a word: `git archive` drops every path marked `export-ignore` in `.gitattributes`,
and some repositories mark `README.md` that way. Folder pages are then generated instead of taken from
the README, and links to the dropped files show up in the report as `missing`.

## Front matter

YAML front matter between a first line `---` and a closing `---` or `...` is read and removed from the
page body.

```markdown
---
id: deploy-guide
title: Deploying the service
tags: [operations, deploy]
status: verified
owner: platform team
---

# Deploying the service

…
```

| Key | Effect |
| --- | --- |
| `title` | The page name. Without it, a leading level-1 heading is the name; without that, the file name without `.md`. A leading level-1 heading that repeats the name is removed from the body. |
| `tags` | A list of tag names, or a mapping of tag name to value. At most 50. |
| `status` | The page's workflow status (table below). |
| `description` | In a chapter's `README.md`: the chapter description. |
| The identity key (`id`) | The page's stable identity ([below](#renames-and-identity)). |
| Anything else | Kept in the page's front matter, as JSON: at most 16 KiB once encoded and eight levels deep, with keys up to 128 bytes and strings up to 4 KiB. |

| `status` value (any case) | Workflow status |
| --- | --- |
| `verified`, `approved`, `current` | Verified |
| `in_review`, `in-review`, `in review`, `review` | In review |
| `outdated`, `stale`, `deprecated` | Outdated |
| `draft`, `wip` | Draft (a label; the page is still published) |

Any other status value sets no status and appears as a warning in the report. Invalid YAML, a list at the
top level, a custom tag (`!something`) or a `!php/…` tag stops the run and names the file. Standard YAML
tags such as `!!str` and `!!int` are read as the plain value they name.

## Renames and identity

The mirror recognises a page across runs by its identity: the `id` front matter value when the file has
one, otherwise its path. It also follows these changes and keeps the page, its ID, its comments and its
permissions:

- a file that gains or loses an `id`;
- a file without an `id` renamed or moved without changes to its content, as long as the pairing is
  unique: once the rules above have matched what they can, no other unmatched file or page has exactly the
  same content;
- a `README.md` that appears in or disappears from a deeper folder;
- a folder renamed, when more than half of the files in the new folder that the mirror recognises from
  earlier runs came from the old folder, and no other new folder does the same. A folder split in two
  keeps its ID in neither half.

A file without an `id` that is renamed and edited in the same change becomes a new page, and the old page
goes to the recycle bin. Give an `id` to pages that people link to from outside the book, so their links
and comments survive any rename.

## Links and anchors

Every link and image in a page is checked against the folder.

| Link | Becomes |
| --- | --- |
| To another Markdown file in the folder | A permanent link to its page (`/link/<id>`), which survives page renames. |
| To a folder | Its README page or folder page; a first-level folder without a README links to its chapter. A folder with no Markdown file in it, at any depth, has no page, so the link is reported as `unmirrored`, even with `--files-url`. |
| To a heading (`other.md#install`, `#install`) | The same heading in the mirrored page. Fragments written the way GitHub generates them land on the heading. |
| To another file in the folder (`diagram.png`, `schema.json`) | `--files-url` (images: `--images-url`) plus the file's path. |
| Leaving the folder (`../other/notes.md`) | The base URL joined with the link, when the result stays on the base URL's site. |
| With a scheme (`https:`, `mailto:`) | Unchanged. |

A link that cannot resolve keeps its text and loses its target; an image that cannot resolve is replaced
by its alt text. Nothing points at the wrong page. The report lists each one, with its file and kind:

| Kind | Meaning |
| --- | --- |
| `missing` | The target does not exist. |
| `unmirrored` | A file that is not a page (or an image pointing at a page), and no base URL was given; or a folder without Markdown files. |
| `outside` | The link leaves the folder, and no base URL takes it. |
| `root-relative` | The link starts with `/`; the mirror cannot know what it is relative to. |
| `skipped` | The target is a symbolic link, hidden, has a name that is not valid UTF-8, or was skipped as oversized by `--skip-oversized`. |
| `anchor` | The heading or anchor is not in the stored page, for example because the sanitizer removed the `id` it named. A link to another page loses the fragment and opens at the top of that page; a `#fragment` on the same page stays as written. |
| `invalid` | The link could not be parsed safely. |

A `?query` on a link to a page is dropped, because pages take no query string. The report lists it as a
`dropped-query` warning.

Page links are built from `APP_URL`, including a path mount. After changing `APP_URL`, run the mirror again
to rewrite them.

## Diagrams

A fenced `mermaid` block is drawn in the reader, like a diagram written in the Markdown editor:

````markdown
```mermaid
sequenceDiagram
  Client->>API: request
  API-->>Client: response
```
````

Flowcharts, sequence, state, Gantt, ER, timeline and `xychart-beta` diagrams are covered by the browser
tests.

A block that Mermaid cannot parse is shown as its source, in a code block, followed by the note "This
diagram could not be drawn. Its source is shown instead." The mirror copies the block as written, so the
fix belongs in the file. A common cause in sequence diagrams is a `;` inside message text, which Mermaid
reads as the end of a statement; write it as `#59;`. To catch these before they reach the book, render
your diagrams in the source repository's CI, for example with the Mermaid CLI.

## Read-only pages

A mirrored page shows "Mirrored from `<path>`" (a link when `--files-url` is set) and no edit, move or
delete actions. Mirrored chapters lose their edit actions too, and the book offers no new page, new
chapter or sort.

Writes are refused everywhere with the same message, "This page is mirrored from `<path>` and is
read-only. Change the file and run the mirror again.":

- in the web UI;
- in the REST API, with HTTP 409;
- in the MCP server, as a tool error.

Comments, favourites, watches, permissions, the book's own settings, deleting the whole book, and the
recycle bin keep working. You can also copy a mirrored page or chapter into an ordinary book: the copy is
ordinary, editable content.

### Permissions

Restrict parts of a mirrored book as you would any other: set permissions on a chapter or page. The mirror
never changes permissions. A page or chapter keeps its ID, and so its own permissions, across content
updates and across the renames and moves the mirror recognises ([Renames and identity](#renames-and-identity)).

Two changes in the folder can loosen access:

- A move. A page whose file moves to another folder keeps its own permissions, but inherits from its new
  chapter instead of the old one, as with a move in the web UI. If a page must stay restricted wherever its
  file goes, restrict the page itself or the whole book.
- A removal. If a restricted chapter's folder is removed, or renamed beyond recognition, and comes back,
  its new chapter would start without the restriction. So a run that would remove a chapter or page with
  its own permissions stops before writing, names each one, and exits 1. Move the restriction first (to the
  new chapter, or to the book), then run again with `--allow-restricted-removal`.

### Removed files

When a file disappears, its page goes to the recycle bin. A page restored from the recycle bin is an
ordinary, editable page, and the mirror leaves it alone. If the file comes back, the mirror creates a new
page.

### Stop mirroring

```shellscript
oxshelf mirror:detach --book=handbook
```

The book's pages and chapters stay and become ordinary, editable content. Mirrored pages are stored as HTML,
so the editor opens them as HTML pages.

## The report

Every run prints what it created, updated, moved, removed and left unchanged, how many links it rewrote,
and its unresolved links and warnings: up to 10,000 of each, then a count of the rest. `--json` prints the
same as JSON for scripts.

| Exit code | Meaning | What to do |
| --- | --- | --- |
| 0 | Done: applied, unchanged, previewed or detached. Unresolved links do not change the code. | Read the report for unresolved links. |
| 1 | The run failed: a file, database or I/O error, a refused page, or a preview that could not be written. Nothing was saved. | Fix what the message names, then run again. |
| 1 | The run could not get the write lock in time: after 15 seconds on MariaDB and MySQL, about 20 seconds on SQLite. The message says `timed out acquiring the OxShelf domain lock` on MariaDB and MySQL, `database is locked` on SQLite. PostgreSQL waits until the lock is free. Nothing was saved. | Run again; a timer's next run does this for you. |
| 2 | A usage error: unknown book, bad option, a different `--id-key`. Nothing was saved. | Correct the command. |
| 3 | The run finished and anything it changed is saved, but the report could not be written. | Find out why the output failed, for example a full disk or a closed pipe. The book is current; the next run reports what changed since. |

A run is one database transaction. It either applies completely or not at all. Exit code 3 is the only
failure after which changes may have been saved.

## Keep the book current with a timer

Goal: update a Git checkout every ten minutes and mirror it, as an unprivileged service user. OxShelf needs
read access to the checkout and nothing else; Git credentials, if the repository needs any, belong to Git,
not to OxShelf.

`/etc/systemd/system/oxshelf-mirror-handbook.service`:

```ini
[Unit]
Description=Mirror the handbook into OxShelf
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User=oxshelf
Group=oxshelf
WorkingDirectory=/srv/oxshelf
Environment=OXSHELF_DATA_DIR=/srv/oxshelf
ExecStart=/usr/bin/git -C /srv/docs/handbook-repo fetch --quiet origin main
ExecStart=/usr/bin/git -C /srv/docs/handbook-repo reset --hard --quiet FETCH_HEAD
ExecStart=/usr/bin/git -C /srv/docs/handbook-repo clean -ffdx --quiet
ExecStart=/usr/local/bin/oxshelf mirror:markdown /srv/docs/handbook-repo/docs --book=handbook --files-url=https://git.example.com/acme/handbook/blob/main/docs/ --json
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=/srv/oxshelf /srv/docs/handbook-repo
```

`/etc/systemd/system/oxshelf-mirror-handbook.timer`:

```ini
[Unit]
Description=Mirror the handbook every ten minutes

[Timer]
OnCalendar=*:0/10
RandomizedDelaySec=30
Persistent=true

[Install]
WantedBy=timers.target
```

```shellscript
sudo systemctl daemon-reload
sudo systemctl enable --now oxshelf-mirror-handbook.timer
journalctl -u oxshelf-mirror-handbook.service -n 50
```

How it works:

- The `ExecStart` lines run in order, and a line that fails stops the rest. The book changes only when the
  mirror line saves a run: exit code 0, or 3 when only the report could not be written.
- `fetch`, `reset --hard` and `clean -ffdx` make the checkout match the remote branch exactly (submodules
  aside, see below), also after the branch was rewritten or rewound. The clean step is needed because the
  mirror publishes every Markdown file in the folder, tracked or not: it removes untracked and ignored
  files, including nested repositories. Use this recipe only for a clone that serves the mirror alone: it discards local commits,
  changes and files without asking.
- The recipe does not update Git submodules: after the reset, a submodule's files stay at their old commit,
  and the mirror publishes them. If the folder contains submodules, add these two lines after the clean
  step:

  ```ini
  ExecStart=/usr/bin/git -C /srv/docs/handbook-repo submodule update --init --recursive --checkout --force
  ExecStart=/usr/bin/git -C /srv/docs/handbook-repo submodule foreach --recursive git clean -ffdx --quiet
  ```
- Runs find the book by its slug. Renaming a mirrored book changes its slug, so later runs no longer reach
  it: it keeps its pages and its claim, and stays read-only until you detach it. An empty book that takes
  over the old slug is claimed by the next run.
- A run over an unchanged checkout writes nothing, so a short interval costs only the read.
- The JSON report lands in the journal. Watch it for unresolved links and for the restricted-removal
  refusal.
- Runs take the same lock as other writes. Schedule the first run of a large folder when few people are
  editing: it holds the lock until it finishes, and other writes wait for it. A run that cannot get the lock
  in time exits 1 (see [The report](#the-report)).

## Limits

| Limit | Value |
| --- | --- |
| Entries in the folder (files and folders, including skipped ones) | 50,000 |
| Markdown files | 10,000 |
| One Markdown file | 2 MiB |
| All Markdown together | 256 MiB |
| Front matter | 64 KiB |
| Other front matter keys, stored as JSON | 16 KiB encoded, 8 levels, 128-byte keys, 4 KiB strings |
| Relative path | 1,024 bytes |
| Folder depth | 17 levels |
| Generated HTML per page | 2 MiB |
| Unresolved links and warnings listed in the report | 10,000, then a count |

Exceeding a limit stops the run before it writes anything.

The sanitizer can also refuse a page. By default the run then stops with exit code 1, saves nothing, and
names each refused file with its reason:

- the page is too large for the sanitizer. The message gives its size in bytes and, approximately, in
  HTML nodes, with the limits: 2 MiB (`2,097,152` bytes) and `131,072` nodes (alongside `262,144` markup
  openers, `131,072` total attributes, `128` attributes per tag, and `128` nesting depth). A page within
  both bytes and nodes can still meet another of the sanitizer's limits, such as nesting depth, and the
  message then says so;
- the sanitizer could not produce a stable version of the page: close any unclosed tags, fix misnested ones,
  and split very long text, tables or raw HTML blocks.

The sanitizer works on a whole page at once in a single HTML5 pass — in the mirror and, when content
filtering is on (the default), in the editor, the REST API, and MCP — using an explicit `ResourceLimits`
budget in `laravel-rust-purifier`. On a page with a task list, the sanitizer measures the HTML after an
internal rewrite in which a non-breaking space takes six bytes (`&nbsp;`) instead of two; if that alone
takes the page over 2 MiB, the message reports another limit. One refused page stops the whole run by
default, so run `--dry-run` first: it lists every page over the limits in one pass, including pages that
cross the limit only after link rewriting.

To mirror the rest of the folder while leaving pages over the HTML sanitizer limits out, pass
`--skip-oversized`:

- each oversized page is not created or updated, and an earlier mirrored copy of it is removed like a
  deleted file (still obeying `--allow-restricted-removal`);
- the report lists each skipped page as an `oversized` warning with its path, measured byte and node
  counts, and the limit it met;
- links to a skipped oversized page keep their text, lose their target, and are reported as `skipped`
  (just like links to hidden files or symbolic links);
- non-size errors (invalid YAML front matter, duplicate IDs, unstable HTML, or files over the 2 MiB
  on-disk Markdown scan limit) still stop the run with exit code 1.

When renaming a page, chapter or book would rewrite links in another page past the sanitizer limits, that
referring page is left untouched so it stays readable on every surface, while slug history keeps its old
link working. Legacy imports already stored over the limits still read through the REST fallback (which
sanitizes them in parts), while web views and HTML or plain-text exports return an error.

In raw HTML, a `<pre>` block that starts with a blank line keeps that blank line through storage, page
includes, the web reader, and the REST API. Fenced code blocks are unaffected as well.

Markdown passes raw HTML through, so a placeholder such as `<name>` written outside backticks reaches the
page as an unknown HTML tag. The sanitizer removes the tag, and the page shows the sentence without the
placeholder, as GitHub does. Put such placeholders in backticks.

## What is stored

Mirrored pages are stored as HTML pages; the Markdown source stays in the folder. As a result:

- REST and MCP page reads return the HTML, with an empty `markdown` field;
- the Markdown export converts the HTML back to Markdown, as for any HTML page;
- ZIP exports carry the HTML;
- after `mirror:detach`, the editor opens the pages as HTML pages.

The purifier always cleans mirrored pages, whatever the content filtering setting, so raw HTML in a
Markdown file is held to the same rules as HTML written in the editor. See [Security](security.md).

## Not in this release

- One folder is one book. Links between two separately mirrored folders do not resolve; mirror a
  documentation tree with several sections as one book, with its sections as chapters.
- One way only: no sync back to the files, no Git operations, no webhooks.
- Images and files are linked, not uploaded into OxShelf's media storage.
