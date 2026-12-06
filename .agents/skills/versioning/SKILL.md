---
name: versioning
description: >-
  Decide the version bump for a bowerbird-si package, write the changelog entry and migration
  note, deprecate an API, and design changes so they don't break. Use before every release, when a
  change might be breaking (API, defaults, output, MSRV, framework minor), and when removing or
  renaming anything public.
---

# Versioning and breaking changes

The policy is `STANDARDS.md` section 15. This skill is how to apply it.

## Decide the bump

Look at every change since the last release tag (`git log <last-tag>..HEAD`, the changelog's
Unreleased section, and the fixture diff). If **any** of these happened, it is a breaking release:

- public API removed, renamed or its signature changed; a new required trait or interface method; a
  public type made less general;
- a config key renamed or removed, or a **default value changed**;
- a route, URL, view name, template function, command or event name changed;
- a migration that isn't purely additive;
- **observable output changed**: HTML, formatted strings, JSON shapes, error messages;
- a re-pin to an upstream PHP version that changes output (ports);
- a supported framework release dropped, or a newer framework minor required;
- the MSRV or minimum Go version raised;
- Rust specifics: a variant added to an exhaustive enum, a public field added to a struct users can
  construct, a trait method without a default, a Cargo feature removed, an auto trait (`Send`, `Sync`)
  lost, an exposed dependency type moved to an incompatible version;
- Go specifics: a method added to an interface users implement, a field that makes a comparable struct
  incomparable.

The test behind all of these: **would code, a build or documented behaviour that worked with the previous
release stop working?** If yes, it's breaking, whether or not it's on the list.

| Package version | Breaking | New features | Fixes only |
| --- | --- | --- | --- |
| `0.y.z` | `0.(y+1).0` | `0.y.(z+1)` | `0.y.(z+1)` |
| `x.y.z`, x ≥ 1 | `(x+1).0.0` (Go: new `/vN` path) | `x.(y+1).0` | `x.y.(z+1)` |

**Fix or break?** A patch may only *restore* a promise the previous release made: output it documented,
or (ports) output of the PHP version it already pinned. Name that contract in the changelog entry.
Changing the contract, a documented default, or following a newly pinned PHP version is breaking. When
in doubt, it's breaking.

Widening the framework range while keeping the old floor is compatible. After 1.0, every row above
means a major bump, framework and toolchain changes included.

`kit release` proposes the bump from Conventional Commits; check its proposal against the list above.
Commits don't always say what the diff does: a `fix:` that changes a default is breaking.

## Applications

Apply section 15 to the operator contract and every published library API. Check the data and schema,
configuration, HTTP API, CLI and MSRV. An automatic migration is breaking if the old version can no
longer read the data. Use the largest bump any part needs for the shared release. Mark operator
breaks in the changelog and show how to migrate. The API checker still compares every library target,
including one in the binary crate. It does not check the operator contract.

## Check it

```sh
scripts/kit ci semver    # cargo-semver-checks or gorelease against the previous release on this line
```

On a pull request it **reports** the bump the change needs. `kit release` **enforces** it on the release
pull request, including Go `v0` incompatibilities, which `gorelease` reports without failing. The check
catches API breaks only: changed defaults and output are on you, and on the fixture and golden-test
diffs.

## Write the changelog entry

`CHANGELOG.md`, Keep a Changelog format, under `## [Unreleased]` while working:

```markdown
## [0.4.0] - 2026-12-20

Requires `laravel-rust` 0.3.

### Changed

- **Breaking:** `Config::length` defaults to 6 instead of 5, as in mews/captcha 3.5.
- **Breaking:** requires `laravel-rust` 0.3 (was 0.2).

### Deprecated

- `Captcha::check_api`; use `Captcha::verify` instead. Removed in 0.5.0.

### Fixed

- `str::limit` counts grapheme clusters like PHP's `mb_strimwidth`. Output changes for combining
  characters.

### Migration from 0.3

Before:

    let captcha = Captcha::new(config);

After:

    let captcha = Captcha::builder().config(config).build()?;
```

Every breaking line starts with **Breaking:**. Every breaking release has a migration section with before
and after code.

## Deprecate before removing

1. Add the replacement.
2. Mark the old item:
   - Rust: `#[deprecated(since = "0.4.0", note = "use `verify` instead")]`
   - Go: a paragraph in the doc comment: `// Deprecated: use Verify instead.`
3. Add a "Deprecated" changelog line naming the replacement and the planned removal.
4. Keep it for at least one minor release in `0.x` (until the next major after 1.0).
5. Remove it in a breaking release, with a "Removed" line and a migration note.

## Design so the next change doesn't break

- **Rust:** `#[non_exhaustive]` on public enums, error enums and structs that may grow; builders or
  `Default` plus struct update for options; sealed traits for traits users shouldn't implement; Cargo
  features only add API.
- **Go:** functional options or option structs; no exported fields that may change; small interfaces
  defined where they are used; errors as values with `errors.Is` sentinels.

## Commits and pull request titles

Conventional Commits: `feat: …`, `fix: …`, `docs: …`, `refactor: …`, `test: …`, `chore: …`, with a scope
when it helps (`fix(config): …`) and `!` for breaking (`feat!: …`, `fix(render)!: …`). Explain the
breaking change in a `BREAKING CHANGE:` footer.

## Supported versions and backports

The latest minor gets fixes. When a framework minor forces a breaking release, the previous line gets
security fixes for three months: in the release pull request, update the table in `SECURITY.md` with each
supported line and its end date (an absolute date).

A security fix for the older line is made on a branch from that line's last tag (`release/0.3` from
`v0.3.4`), reviewed like any change, checked against `v0.3.4`, and released as `0.3.5`.

## Yank or retract

Only for versions that are unsafe or badly broken, and only after a fixed version is out:

- Rust: name each crate and version, from the repository root: `cargo yank -p <crate> --version 0.4.1`.
  Say why in the changelog.
- Go: add `retract v0.4.1 // reason` to `go.mod` in the module's **newest** release (Go reads
  retractions from the latest version), and keep the directive in later releases. Check with
  `go list -m -retracted <module>@latest`.
- Publish the exact upgrade step for users (the version to move to).

Never yank to signal a deprecation. Never move a released tag.
