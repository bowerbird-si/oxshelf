---
name: new-package
description: >-
  Start an original (non-port) bowerbird-si package for Laravel for Rust or Laravel for Go. Use
  when a package is not a port of a PHP package: writing its design spec and decision log,
  generating the repository with kit new --kind original, and reaching the publish bar.
---

# Start an original package

An original package has no PHP oracle. Its promise is its own spec, so the spec comes first and the
tests prove it. The rules are in `STANDARDS.md`; the port-only rules (parity, upstream tracking) don't
apply. Use the `port-package` skill for `kind = "port"` or the Rust-only `kind = "app-port"`.

## 1. Check the name and the need

- Search crates.io, pkg.go.dev, GitHub and the docs site for the name and for existing packages that
  do the job. If one exists and is maintained, contribute there instead.
- Laravel-shaped packages use `laravel-rust-<thing>` or `laravel-go-<thing>`, Blade companions use
  `oxblade-<thing>`, and application ports use `ox<name>` (`STANDARDS.md` section 1). A package that isn't
  tied to Laravel may use its own name.

## 2. Generate the repository

```sh
git clone https://github.com/bowerbird-si/package-kit bowerbird-kit
bowerbird-kit/bin/kit new <name> --lang rust --kind original
```

The generator writes `design/SPEC.md`, `design/decisions/`, the docs skeleton, `kit.toml`, the thin CI
wrapper and the vendored skills. There is no `conformance/` and no `parity.toml`. Commit the scaffold
on its own.

## 3. Write the spec

`design/SPEC.md` says what the package does, for whom, and what it does not do. It lists:

- the public API, with an example of each part;
- configuration and defaults;
- behaviour at the edges: errors, empty input, limits, concurrency;
- what is out of scope;
- if the package borrows behaviour from another project (a template language, a protocol), which
  version, and how far it follows it. Credit it in the README and `NOTICE`.

Each choice the spec leaves open is decided in `design/decisions/NNNN-<slug>.md`: context, decision,
consequences. Keep decisions short and dated.

## 4. Build

1. The smallest real use, end to end, with tests.
2. Golden tests for observable output (rendered HTML, formatted strings): a changed golden file is a
   visible, reviewed change (the `versioning` skill says when it is breaking).
3. The rest of the spec, one feature per pull request, each with tests and docs.
4. Security-sensitive packages: the threat model in `design/threat-model.md` first, fuzz targets for
   every parser of untrusted input.

Design for change without breaking (the `versioning` skill).

## 5. Docs and README

- User docs in `docs/` (the `package-docs` skill). Internal material stays in `design/`.
- The README follows the contract and badge rules (the `readme` skill). Speed claims need `kit bench`.

## 6. The publish bar

- `scripts/kit ci` passes, including `oss-check`;
- the spec's features are implemented or listed as not yet done in the README;
- the quick start compiles in CI;
- a design review by someone who didn't write the code;
- the release follows the `release-package` and `versioning` skills.
