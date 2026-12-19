---
name: port-package
description: >-
  Port a PHP (Laravel) package to Laravel for Rust or Laravel for Go in a bowerbird-si repository.
  Use when starting or continuing a port, building its coverage matrix and parity.toml, deciding
  the build order, or porting the same PHP package to Rust and Go in parallel.
---

# Port a PHP package

A port promises PHP's behaviour in Rust or Go, proven by fixtures that PHP itself generates. The
rules are in `STANDARDS.md` (sections 2, 5, 15 and 16); this skill is the order of work.

## 1. Read the PHP package at a pinned commit

1. Pick the upstream version to follow (the latest stable release) and record its full commit SHA.
2. Check the licence first, before anyone reads the source. `kit new` looks it up on Packagist or GitHub and records it in
   `parity.toml` (`[upstream] license`) and fetches the licence text into `NOTICE`. Check both against the
   licence files at the pinned commit.
   - **MIT-style** (MIT, BSD, ISC and similar): you may translate code. `NOTICE` keeps the upstream's
     licence text below its name.
   - **Anything else** (Apache-2.0, GPL, LGPL, AGPL, MPL and similar): never copy, translate or adapt
     its code or data. Use the two-session process in "Independent implementations" below.
   - **A licence the kit can't classify**: stop and ask a maintainer. If they decide, record
     `porting = "independent"` in `[upstream]`.
   - Never port from php-src, ICU or other C sources, whatever the licence; implement from behaviour.
3. Read the source, the tests and the docs at that commit. Read the tests closely: they list behaviour
   the docs skip. For an independent implementation, only the spec writer reads them.
4. List every ability: public methods, helpers, facades, config keys and their defaults, routes,
   commands, views, events, validation rules, translations, middleware. This list becomes the coverage
   matrix.

## 2. Generate the repository

```sh
git clone https://github.com/bowerbird-si/package-kit bowerbird-kit
bowerbird-kit/bin/kit new laravel-rust-<thing> --lang rust --kind port --upstream vendor/package@1.2.3
```

Use `--lang go` and `laravel-go-<thing>` for Go. The generator writes the workspace, `kit.toml`,
`parity.toml`, `conformance/`, the docs skeleton, the thin CI wrapper and the vendored skills. Commit the
scaffold on its own before any feature.

For a Rust application, name it `ox<name>` and use `--kind app-port`. For example:

```sh
bowerbird-kit/bin/kit new oxsample --lang rust --kind app-port --upstream github.com/owner/app@v1.2.3
```

The kit resolves the tag to a commit and regenerates fixtures from that commit. Check the pin and
licence when updating them. Record the pinned source, licence and porting method of each
reimplemented dependency in `design/`. Apply the same licence and independent implementation rules.

## 3. Write the coverage matrix

Fill `parity.toml` (format in the kit's `parity/README.md`): one `[[ability]]` row per item from step 1,
all `planned` at first. Mark the abilities a typical app uses as `core = true`; at least one row is core.
The matrix is the plan: nothing is dropped silently. Have someone check the inventory against the PHP
package before building on it. A row leaves `planned` only as `covered` (with tests) or `diverged` (with
a reason a reviewer accepted).

## 4. Design natively

- Read the framework's conventions (service providers, config, views, validation) and fit them. Don't
  copy PHP's class shapes when Rust or Go has a better idiom: traits and builders in Rust, functional
  options in Go.
- Keep PHP's names, in the language's case (`Str::limit` becomes `str::limit` in Rust, `str.Limit`
  in Go), so people can find the equivalent.
- Put framework-free logic in a core crate or package; keep the adapter thin.
- Design for change without breaking (the `versioning` skill): non-exhaustive enums, builders or
  options, typed errors.
- Record decisions in `design/decisions/`.

## 5. Build order

1. **The oracle first.** Set up `conformance/php` with the pinned package and write the first cases.
   The `php-parity` skill has the details.
2. **Core behaviour and one real flow, end to end.** For a captcha: generate, render, verify, in a
   route. One real flow finds design mistakes that unit work hides.
3. Then the remaining abilities, row by row. Each row lands with its cases, fixtures, Rust or Go code,
   tests and docs in one pull request.
4. Security-sensitive packages add the threat model in `design/threat-model.md` before the first
   feature, and fuzz targets for every parser of untrusted input.

## 6. Docs and README

- User docs in `docs/` (the `package-docs` skill).
- The README follows the contract and the badge rules (the `readme` skill). Run `scripts/kit readme`
  to regenerate the parity table and counts.
- Public library items have doc comments naming the PHP equivalent, with an example. Document an
  application binary by its CLI and operator contract.

## 7. The publish bar

Before the first release, all of these hold:

- `scripts/kit ci` passes, including `oss-check`;
- the parity level is at least `core`, and every `covered` row has tests;
- the quick start compiles in CI;
- "Differences from PHP" lists every `diverged` row;
- an independent `review-port` audit is done; security-sensitive packages also have an independent security
  review of the release candidate;
- for an independent implementation, a provenance review: the code, the fixtures and every shipped file
  contain nothing copied from the upstream, and the `design/SPEC.md` log holds;
- the release follows the `release-package` and `versioning` skills.

## Independent implementations: two sessions

A port of a package that isn't MIT-style (Apache-2.0, GPL, LGPL, AGPL, MPL and similar) ships under plain
MIT, so it must contain nothing derived from the upstream's code. Split the work between two sessions
(people or agents) that share no working context:

- **The spec writer** may read the PHP source, tests and docs. It writes `design/SPEC.md`: what each
  ability does, its inputs, outputs, errors, defaults and edge cases, in plain prose. It names the
  public specifications the package follows (a standard, a registry, an RFC). It writes the conformance
  cases, runs the PHP package to generate the fixtures, and reviews them: they record facts about the
  output, never upstream templates, generated code, bundled assets or copied data. The spec contains no
  code, no pseudocode that follows the source's structure, no private names from the source, and no
  tables or data copied from it.
- **The implementer** never reads the PHP source or tests. It works from `design/SPEC.md`, the public
  specifications, the PHP package's published documentation and the fixtures. Data tables come from
  their original public source (for example a standards body's registry), never from the PHP package's
  files.
- Questions go from the implementer to the spec writer, and answers come back as prose or new cases.
- If the implementer reads the source by accident, it stops. The spec writer reviews the work it did
  since then and removes anything that may be derived; a new implementer continues.
- `design/SPEC.md` ends with a short log: who wrote the spec, who implemented, and any handover. The
  release reviewer reads it.
- The README's `Provenance` section and `NOTICE` say the port is an independent implementation that
  contains no code from the upstream (the kit generates both; `oss-check` requires them). Don't call it
  "clean-room".
- The README, the docs index and the package descriptions lead with "Independent Rust implementation of
  the behaviour of `vendor/package`" (or "Independent Go implementation…"), never "port of".

## Porting one package to Rust and Go in parallel

Two sessions, one per language, working at the same time:

- **One fixture set, one owner.** One port owns `conformance/` (usually the one that started first).
  The other pins the owner's fixtures at a commit and reads the same files. Changes to the fixture
  format go through the owner.
- **Share findings, not code.** When one side learns how PHP behaves (an edge case, a default, an
  ordering), it tells the other side and adds a case to the shared fixtures.
- **Shared design, native code.** Security design (token format, verification, storage) is agreed once
  and written down in both `design/` folders; each port implements it natively.
- **Independent versions.** The ports release on their own schedules and version numbers; each
  `parity.toml` names the upstream version it follows.
- **Advisories cover both.** A security problem found in one port is checked in the other before either
  advisory is published.
