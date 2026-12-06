---
name: review-port
description: >-
  Independently audit a bowerbird-si package before a release, as a reviewer who did not write it.
  Use when asked to review a port or an original package for release: the coverage matrix against
  the code and fixtures, the README claims, the security tier and the version bump.
---

# Review a package before a release

This review is the main quality gate when many packages are built quickly. Its job is to find claims
that aren't true. Do it as someone who did not write the package, and read the code, not the summary.

## Ground rules

- You didn't write the package. If you did, stop and ask for another reviewer.
- Every claim needs evidence you have seen: a test you ran, a file you read, a fixture you regenerated.
- Report findings with a file and line. Separate "must fix before release" from "later".

## 1. Build and run

```sh
scripts/kit ci          # everything CI runs
scripts/kit parity check  # ports: regenerate in the pinned image and compare
```

Both must pass on the commit you review.

## 2. The matrix (ports)

For **every `core` row**, and up to ten more `covered` rows chosen across the matrix (all of them if
there are fewer):

- open the named tests: do they check the ability, or only that it runs?
- does a fixture cover the defaults and an edge case?
- break the implementation on purpose (flip a condition, change a default): does a test fail?

For every `diverged` row: is the reason real and is it in "Differences from PHP"? A row marked
`covered` with a stub implementation is the most serious finding.

Compare the matrix with the PHP package at the pinned commit: is any ability missing from the matrix?
Are the `core` rows the ones a typical app uses? Does each `covered` row name a specific test or case,
not a whole file shared by every row? Report covered, diverged and planned counts separately.

## 3. The spec (original packages)

Walk `design/SPEC.md`: each feature is implemented and tested, or the README says it isn't done yet.

## 4. The README and docs

- Each badge is backed by its check (`STANDARDS.md` section 16).
- The quick start compiles and does what the text says.
- Benchmarks have their method and reproduce within reason.
- No hype words, no personal names, no claim without evidence.
- The compatibility table matches the manifest and CI.

## 5. Security tier

If `security_sensitive = true` (or should be; say so if the flag is off for a package that handles
authentication, secrets, uploads or untrusted input):

- `design/threat-model.md` exists and matches the code;
- fuzz targets exist for every parser of untrusted input, and have run;
- secrets are never logged, stored in plain text or compared in non-constant time;
- failures fail closed.

For a security-sensitive package, your audit is one of the two independent reviews the release needs; the
other is a dedicated security review. Record your verdict in the release pull request. If you find
something you can't settle, say so plainly: a maintainer decides before the release.

## 6. Version and changelog

- The bump matches the changes (the `versioning` skill): any breaking change, including output and
  defaults, means the breaking bump.
- The changelog marks breaking lines and has migration notes.

## Report

Write the findings in the release's pull request or issue: what you checked, what you ran, each
finding with its location, and a verdict: ready, ready after the listed fixes, or not ready.
