---
name: adopt-kit
description: >-
  Bring an existing bowerbird-si repository onto the package kit, or take a newer kit release in a
  package. Use when a repository has no kit.toml yet, when kit upgrade is due (the central daily
  report says the package is behind), or when oss-check says vendored files don't match the pinned
  kit.
---

# Adopt the kit, or upgrade it

Packages take kit releases when someone next works on them. No bot opens upgrade pull requests.

## Upgrade a package to a newer kit

1. Get the kit at the release you want:

   ```sh
   git clone https://github.com/bowerbird-si/package-kit bowerbird-kit   # or: git -C bowerbird-kit fetch --tags
   git -C bowerbird-kit checkout kit-vX.Y.Z
   ```

2. In the package, on a branch:

   ```sh
   ../bowerbird-kit/bin/kit upgrade
   ```

   It updates, in one change: the pin in `kit.toml`, the workflow pin in `.github/workflows/ci.yml`, the
   vendored skills in `.agents/skills/` and the skills index. It prints the kit's changelog since your
   old pin.
3. Read that changelog. Apply any manual steps it lists.
4. Run `scripts/kit ci`. Every test the package had must still pass.
5. Commit as `chore: upgrade the package kit to vX.Y.Z` and open a pull request.

Never edit vendored skills in place: `oss-check` compares them with the pinned kit. Package-specific
skills live in `.agents/skills/` under names the kit doesn't use.

## Bring an existing repository onto the kit

1. On a branch, from the package's root, run the kit with the package's language and kind, for example:

   ```sh
   ../bowerbird-kit/bin/kit upgrade --adopt --lang rust --kind port
   ../bowerbird-kit/bin/kit upgrade --adopt --lang go --kind original
   ```

   It writes `kit.toml`, `scripts/kit`, the CI wrapper, the vendored skills, `CLAUDE.md` and the
   `.claude/skills` link, and leaves existing files alone. Choose the kind carefully: a port is a package
   that promises a PHP package's behaviour.
2. Run `scripts/kit oss-check` and fix what it reports, in this order:
   1. licence and copyright (MIT, Bowerbird SI);
   2. wording: the "not affiliated" line, no personal names or email addresses, and the trust line matching
      `trust_line` in `kit.toml` (ask the maintainers; it defaults to false);
   3. the badge row and README sections (the `readme` skill);
   4. workflows: replace the old CI with the thin wrapper; remove scheduled workflows, Renovate and
      Dependabot configs;
   5. docs: `docs/index.md` links every page; move internal specs, plans and status pages to `design/`;
   6. ports: write `parity.toml` from the existing coverage matrix (the `php-parity` skill), and point
      `[regenerate]` at the existing fixture command.
3. Merge the existing `AGENTS.md` with the template: keep the package's own rules, take the kit's
   sections.
4. Run `scripts/kit ci`. Every test the package had must still pass.
5. Several small pull requests are fine; the first one adds `kit.toml` and the wrapper.

## Go: keep the toolchain current

A Go package's `go.mod` has `toolchain go1.X.Y`, the newest patch release of its minimum Go minor. CI builds
and runs the tools with it, so govulncheck doesn't report standard-library fixes the package can't control.
When you next work on the package, raise it to the newest patch (`go get toolchain@go1.X.Y`). It doesn't bind
importers; `go 1.X` stays the minimum that `kit ci minimum` tests.

## When the framework minor changes in the same upgrade

Requiring a new framework minor (for example `laravel-rust` 0.1 to 0.2) drops the old one, so it is a
breaking change for the package: the next minor in `0.x`, a major after 1.0 (the `versioning` skill). Do
it in its own pull request, not inside the kit upgrade.
