---
name: readme
description: >-
  Write or review the README of a bowerbird-si package: the section order, the fixed badge row,
  the evidence sections (parity table, differences from PHP, benchmarks with method, counts), and
  the voice with its banned words. Use when creating a README, adding a badge, making a claim, or
  when oss-check flags the README.
---

# The README

The README decides in seconds whether a developer trusts the package. Every signal in it must be true
and backed by a check (`STANDARDS.md` sections 4 and 16).

## Section order

1. `# <package name>`, the badge row, then one paragraph: what it does and for whom. A port's first
   sentence starts with "Rust port of [`vendor/package`](link): " (or "Go port of …"): people and agents
   search for the PHP name, which our crate names don't contain. Keywords and topics carry it too
   (`STANDARDS.md` 16, findability).
2. **Quick start**: install plus a short program. It lives in the package's examples (a Rust example, a
   Go `Example` function) and compiles in CI; the README shows the same code. When it needs an app (a
   service provider, a route, a validation rule), it compiles but doesn't run on its own; say so.
3. **PHP parity** (ports): the generated table.
4. **Differences from PHP** (ports): each `diverged` row, plainly.
5. **Installation and configuration.**
6. **Compatibility**: the framework range, MSRV or Go version.
7. **Related packages**: the public Rust or Go twin and other packages from `kit.toml`.
8. **Contributing**: a short, plain welcome. Contributions of every size are welcome, AI-assisted ones
   included ("please say what you checked"); run `scripts/kit ci`; link `CONTRIBUTING.md`; open an issue
   if unsure.
9. **Credits**: the PHP package and other upstream projects, by name and link. Legally required notices
   stay in `NOTICE`.
10. **Status and licence**: the maintenance status, "Community package, not affiliated with Laravel.",
   MIT, and the trust line only if `kit.toml` opts in. Generated icon data crates distinguish MIT code
   from the licence terms of each asset set and point to the crate's `NOTICE` and `LICENSES/`.

Longer material goes in `docs/` (the `package-docs` skill).

## Related packages

Add a `[[readme.related]]` entry in `kit.toml` with `package = "oxblade-icons"` and
`why = "Icon components for oxblade templates"`. Use a public `bowerbird-si` repository and a single
line of up to 80 characters, with no links or final period. You can list up to six, with no repeats.
The twin comes first: paired names are automatic, or set `[readme] twin` for a differently named
package in the other language. Run `scripts/kit readme` online to update the section.

## The badge row

One line directly under the title with at most seven signal badges in the order below, then the
community link. `kit readme` writes the row between the `<!-- kit:badges -->` markers. Never edit it by
hand or add badges beside it.

| # | Badge | Rust | Go |
| --- | --- | --- | --- |
| 1 | CI | ✓ | ✓ |
| 2 | Status | `pre-release` until the changelog has a dated release section, then `alpha`, `beta` or `stable` (`[package] status`), plus the maintenance status when it isn't `active` | same |
| 3 | Registry | crates.io version, once released | pkg.go.dev reference, once tagged |
| 4 | Docs | docs.rs once released, otherwise the guide | the guide |
| 5 | PHP parity | ports: level and fixture count from `parity.toml` | same |
| 6 | Toolchain | MSRV | Go version |
| 7 | Licence | MIT (left out for mixed-licence workspaces or to stay within seven) | MIT |
| 8 | Safety | `unsafe` forbidden (every first-party library crate), or OpenSSF Scorecard once its report is published | Scorecard once published |
| | Community | Static Discord link to https://bowerbird.si/community, outside the signal cap | same |

The docs badge links the guide on the docs site when `[readme] listed = true`, and `docs/index.md` otherwise.
Set `listed = true` as soon as the package's listing is approved, before the site lists it: the site only
lists packages that say `true` at the pinned commit.
In the release pull request that adds the first dated changelog section, set `status` to `alpha`, `beta`
or `stable` and run `scripts/kit readme`; the badges then stay the same when the tag is created.

Skip download counts until they are worth showing. Omit star and social counts, vanity badges such as
"made with", and badges for things CI doesn't check. The Discord badge shows no count.

## Generated sections

`kit readme` fills the parts between markers from `parity.toml`, the fixtures and the tests:

```markdown
<!-- kit:parity -->
… generated table …
<!-- /kit:parity -->

<!-- kit:counts -->
… tests, parity fixtures, fuzz targets …
<!-- /kit:counts -->
```

Don't edit inside the markers; edit the source and rerun `scripts/kit readme`. CI fails when the
generated parts are stale.

## Claims need evidence

- **Speed:** only with a `kit bench` result: hardware, command, versions, date, raw numbers next to a
  named baseline (for a port, the PHP original; for an original package, the measured alternative). No
  speed adjective without one.
- **Compatibility:** only versions CI tests.
- **Parity:** only `covered` rows with tests; the level comes from the matrix.
- **Security:** describe what the package does ("answers are hashed with …"), not adjectives.
- **Production use:** the line "Used in production across multiple projects" appears when
  `trust_line = true` in `kit.toml`, a maintainers' decision. Don't name the projects.

## Voice

- Plain, short sentences. Concrete before abstract: show the call and its output.
- Use the reader's words: "PHP's `Str::limit`", not internal names.
- No emoji in headings.
- No promotional words in prose. `oss-check` keeps the list (*blazing, seamless, robust, comprehensive,
  powerful, leverage, effortless, cutting-edge* and similar) and checks README and docs prose, skipping
  code, link targets and quotations. Say what the thing does instead.
- No email addresses or personal names. Credit projects by link.
- No UTM or other tracking parameters in links.

## Check

```sh
scripts/kit readme      # regenerate the generated sections
scripts/kit oss-check   # badge row, banned words, wording rules
```
