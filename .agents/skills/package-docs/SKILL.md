---
name: package-docs
description: >-
  Write the user documentation of a bowerbird-si package in docs/, in the format the docs site at
  oss.bowerbird.si publishes. Use when adding or changing a docs page, the docs index, the package
  home page (docs/home.toml), or when docs checks fail.
---

# Package docs

The docs site (`https://oss.bowerbird.si`, repository `bowerbird-si/docs`) publishes each package's
`docs/` folder at a pinned commit. The docs live in the package; the site never edits them.

## The format

- Publishable pages are Markdown files directly in `docs/` (no subfolders, no symlinks).
- `docs/index.md` is the overview and the entry point. It links every page, in reading order: that
  order is the site's navigation. **A page that isn't linked from the index fails the docs build**,
  unless the site's catalogue entry lists it in `extra_pages` or `exclude`.
- One `# Title` per page, first line. The first paragraph is a full sentence of 40 to 200 characters: the
  site uses it as the page's search description ("Add the crate:" is too short). Plain Markdown, relative links (`[Strings](strings.md)`,
  `[the limit section](strings.md#limit)`). Images and other assets sit next to the pages.
- Files and folders whose names start with `_` or `.` are drafts and never published.
- Code examples are literal: `{{ … }}` and `{% … %}` stay as written.
- No email addresses, `mailto:` links or personal names. Credit projects and packages by link; legally
  required notices stay in `NOTICE`.
- Laravel packages say "Community package, not affiliated with Laravel." on the index page.
- `docs/home.toml` (optional) is the package's home page on the site: tagline, lead, install, features
  and examples. Every claim and example must be true in the package's README.

## What goes where

| Where | What |
| --- | --- |
| README | The front page: what it does, quick start, evidence (the `readme` skill) |
| `docs/` | Guides and reference for users: getting started, each feature, configuration, migrating from PHP, FAQ |
| `design/` | Specs, decisions, threat models, plans: for maintainers, not published |
| rustdoc / Go doc | The API, with the PHP equivalent and an example on every public item |

A port's docs include "Migrating from PHP": each PHP call and its equivalent.

## Check

```sh
scripts/kit oss-check      # runs the docs site's validator over docs/
```

It checks that the index links every page, each page has one title and relative links resolve. It runs
the docs site's own validator at the commit the kit pins. The site validates again when it publishes,
with its own validator and catalogue entry, so keep `extra_pages` and `exclude` in mind when you add a
page that isn't linked.

## Publishing

A package appears on the site once it is approved for publication and its repository is public: a
maintainer adds it to the docs site's `packages.toml` with a pinned commit. After a docs change, the
site picks it up when that pin moves.
