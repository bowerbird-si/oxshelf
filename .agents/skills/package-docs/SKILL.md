---
name: package-docs
description: >-
  Write and review the user documentation of a bowerbird-si package in docs/, in the format the docs
  site at oss.bowerbird.si publishes. Use when creating or expanding docs pages, adding a cookbook or
  troubleshooting guide, writing docs/home.toml, or fixing docs validation errors.
---

# Package docs

The docs site (`https://oss.bowerbird.si`, repository `bowerbird-si/docs`) publishes each package's
`docs/` folder at a pinned commit. Package documentation lives in the package repository; the site
never edits it.

Good package docs take a developer from zero to a working feature in minutes, answer common tasks
with complete recipes, explain how errors behave, and let someone migrating from PHP verify every
difference without reading source code.

## Required and recommended pages

Keep `docs/index.md` as the entry point and link every published page in reading order: start ->
concepts and guides -> cookbook -> reference -> migration -> troubleshooting and security. Scale the
page count to the package: small single-purpose utilities may combine cookbook recipes or
troubleshooting as sections of an existing guide rather than adding thin pages, while packages with
several areas split them into dedicated pages.

| Page | Role | When required |
| --- | --- | --- |
| `docs/index.md` | One-paragraph overview, reading-order table ("If you want to... / Read"), and the Laravel disclaimer for `laravel-*` packages | Always |
| `docs/getting-started.md` | Prerequisites, exact install command, one minimal runnable example, one framework setup step (when the package integrates with a framework), and "Next" links. Keep it focused on a newcomer's first five minutes; put advanced or internal extension APIs on their own page | Always |
| Concepts and feature guides (`docs/<topic>.md`) | One focused page per major feature or mental model (for example `layouts.md`, `components.md`, `validation.md`, `configuration.md`, `testing.md`, `extending.md`). Explain why a design rule exists before listing options | When a package has multiple areas |
| `docs/cookbook.md` | Task-oriented, end-to-end recipes for real jobs a developer ships, not isolated three-line method calls. Large packages may split cookbooks by domain (for example `cookbook-forms.md`); small utilities may use a `## Recipes` section in a guide | Every published package |
| Reference (dedicated pages or tables) | Options, config keys, environment variables, error variants or sentinels, CLI flags and defaults. Complement rustdoc or Go doc rather than duplicating raw signatures | When a package has options, config or CLI |
| `docs/migrating-from-php.md` | Before/after code pairs, a mapping table from PHP calls and config keys to Rust or Go, every deliberate difference (`diverged` rows) with what to do instead, and migration traps | All ports, and original packages matching a PHP ecosystem |
| `docs/troubleshooting.md` or `docs/faq.md` | Symptom -> cause -> fix entries for real failures (error variants/sentinels, proxy/session/encoding/escaping mistakes, test-clock or fake setup) plus short answers to recurring questions. Small utilities may fold this into a guide section | Every published package |
| `docs/security.md` (or dedicated safety page) | Trust boundaries, what the package enforces, and what the application must still do (for example `dont_flash`, CSP, URL allowlists, rate limits, work limits). Link `../SECURITY.md` for vulnerability reports | Required when `security_sensitive = true` or when handling untrusted input, auth, payment data, sessions or HTML |
| `docs/home.toml` | The package landing page at `/<slug>/`. Schema: required `tagline` (<= 120 chars; rendered description including any port prefix must be at least 40 chars), optional `lead` (<= 600 chars) and `install` (<= 200 chars), 0 to 8 `[[feature]]` entries, and 0 to 6 `[[example]]` blocks. Editorial target for listed packages: 4 to 8 features and 2 to 4 examples | Recommended for every listed package |

### Writing a cookbook recipe

Every recipe solves one concrete task from start to finish:

1. **Goal:** one or two sentences stating what the reader will build and when to use the pattern.
2. **Setup:** any extra Cargo feature, crate, Go import, route, or config needed beyond Getting started.
3. **Complete code:** the full template, handler, model, rule, or configuration that works together.
4. **How it works and pitfalls:** explain the non-obvious parts, error handling, edge cases, and security
   or performance notes.

Scale recipe count to package scope: 2 to 3 focused recipes for a small utility, 4 to 8 for a typical
package, and 8 or more for a multi-crate or framework-core package.

## The format

- Publishable pages are Markdown files directly in `docs/` (no subfolders, no symlinks).
- `docs/index.md` links every publishable page in reading order; that order sets the site's sidebar
  and previous/next links. Link every publishable page from `docs/index.md`: `oss-check` builds its
  validation entry without `extra_pages` or `exclude`, so an unlinked page fails package CI even if
  the docs site catalogue lists it later.
- One `# Title` per page on the first line.
- **Opening summary:** the first paragraph under `# Title` is plain prose (not a heading, list, table
  or code fence) of **40 to 200 characters**. The site uses it as the page's meta and search
  description (trimming summaries over 160 characters).
- Plain Markdown and relative links (`[Cookbook](cookbook.md)`, `[Limits](security.md#limits)`,
  `[Security policy](../SECURITY.md)`, `[Design record](../design/SPEC.md)`). The docs validator
  checks `#anchor` fragments on published package pages and checks that relative links to other
  repository files exist (rewriting them to pinned GitHub URLs without checking fragments inside
  them). Images and other static assets sit next to the pages in `docs/`.
- Files and folders whose names start with `_` or `.` are drafts and are never published.
- Code blocks are literal: `{{ … }}` and `{% … %}` stay as written. Always declare a language tag on
  fenced code blocks (such as `rust`, `go`, `blade`, `toml`, `html`, `json`, `shellscript`).
- **Install commands must match release status per artifact:** before a crate or module's first
  release, never write registry installs for that unreleased artifact (`cargo add my-crate`,
  `go get .../pkg@v0.1.0`); use `--git`, `--path`, a bare Go module path, or `@latest`. In an
  independent Rust workspace (`independent_crates = true`), apply this rule per published crate.
  `kit release --apply` switches the package's own git installs to registry installs at the first
  release. `oss-check` fails if a released artifact's `docs/home.toml` install still uses git.
  Once released, prefer minor ranges (`"0.3"`) in `Cargo.toml` snippets unless pinning a CLI release.
- Don't restate volatile release facts (exact patch version, MSRV, framework patch, licence text)
  across many pages where they go stale; the site renders those facts from `CHANGELOG.md`, manifests
  and `LICENSE`.

## Voice and accuracy

Follow `STANDARDS.md` sections 3 and 16 and the `readme` skill:

- Plain, short, direct sentences in second person ("you") or imperative mood. Show concrete input,
  the call, and the output before explaining edge cases.
- Document failure paths alongside happy paths: name the exact Rust error enum and variant or Go
  sentinel error, say what triggers it, and show how callers match or recover from it.
- Every claim about behaviour, defaults, limits, or parity must match the code and tests at the
  documented commit. When unsure, read the implementation or run a test.
- No emoji in headings, no promotional words (enforced by `oss-check`), no speed claims without a
  reproducible `kit bench` result.
- No email addresses, `mailto:` links, personal names, or UTM parameters. Credit projects and
  packages by link; legally required notices stay in `NOTICE`.
- Name Bowerbird only when `used_in_bowerbird = true` in `kit.toml`.
- Laravel packages say `Community package, not affiliated with Laravel.` on `docs/index.md`.

## Examples and verification

Every example in `docs/` must match the package version being documented and be verified by CI or a
test before merging:

- **Rust and Go code:** back every non-trivial snippet — especially Getting started, `docs/home.toml`
  examples, and cookbook recipes — with code that CI already compiles and tests: Rust `examples/`,
  integration tests under `tests/`, or doc tests; Go `Example*` functions or `*_test.go`. Assert the
  output whenever a recipe promises a specific result (a Go `Example*` without `// Output:` is
  compile-checked only). When a framework snippet needs an app router, database, or request context
  and cannot run as a standalone `main`, still compile-check it in a test or example binary and state
  what setup it assumes.
- **Commands, configuration and templates:** exercise CLI invocations, TOML/config snippets, and
  template examples through their consuming tool, parser, or test fixture rather than authoring
  untested output by hand.
- **Never leak rustdoc hidden lines** (`# Ok::<(), Error>(())`, `# fn main() {`) into `docs/*.md` or
  `docs/home.toml`. Strip rustdoc scaffolding from website Markdown; use `fn main() -> Result<...>` or
  clean focused snippets backed by compiled examples or tests instead.
- Never rename or delete published pages casually: changelogs, READMEs, and external bookmarks link
  to existing slugs.

## Cross-links

- Link between pages in the same package with relative paths (`[Validation](validation.md#rules)`).
- Link repository files outside `docs/` with relative paths (`[Security policy](../SECURITY.md)`,
  `[Design spec](../design/SPEC.md)`): they work on GitHub and `sync.py` rewrites them to pinned
  GitHub URLs on the docs site. `design/` is not published as site pages.
- Link related sibling packages via their docs site URLs (`https://oss.bowerbird.si/<slug>/` or
  `https://oss.bowerbird.si/<slug>/docs/<page>/`) rather than raw GitHub `blob/main/docs/...` URLs.
  Use the package or guide name as the link text (for example `[oxblade-icons](https://oss.bowerbird.si/oxblade-icons/)`).

## What goes where

| Where | What |
| --- | --- |
| `README.md` | Front page: what it does, compiled quick start, parity/evidence, install, compatibility, credits (`readme` skill) |
| `docs/home.toml` | Package landing page on the docs site: tagline, lead, install, feature grid, short examples |
| `docs/*.md` | User guides, concepts, cookbook recipes, reference, PHP migration, troubleshooting and security notes |
| `design/` | Maintainer specs, decision records, threat models and plans (not published on the docs site) |
| rustdoc / Go doc | Item-level API docs with PHP equivalents and runnable doc tests or `Example*` functions |

## Check

Run both the kit checks and the package tests before opening a pull request:

```sh
scripts/kit oss-check      # wording, banned words, badges and pinned docs validator
scripts/kit ci             # formatting, lints, tests, doc tests, examples and oss-check
```

When the docs site has newer rules than the kit's pinned validator, also check directly against a
clean checkout of `bowerbird-si/docs` `main`:

```sh
python3 /path/to/docs/scripts/sync.py check-package . --slug <slug> --ecosystem <ecosystem> --kit-dir /path/to/package-kit
```

Pass `--entry <file>` with a single-package `[[package]]` entry if you need to reproduce catalogue
settings such as `extra_pages` or `exclude`. Add `--registry` only when the newest dated changelog
version already has its matching release tag on crates.io or the Go module proxy (for independent
Rust workspaces, pass `--registry-artifact <crate>` only for members whose newest dated version has a
matching `<crate>/vX.Y.Z` tag).

## Publishing

A package appears on the site once it is approved for publication, its repository is public, and
`[readme] listed = true` is set in `kit.toml`: a maintainer adds it to `bowerbird-si/docs`
(`packages.toml`) at a pinned commit on the default branch. After a docs pull request merges, move
that commit pin in `bowerbird-si/docs` so the site publishes the update.
