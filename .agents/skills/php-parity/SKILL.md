---
name: php-parity
description: >-
  Prove a bowerbird-si port matches PHP. Use when writing conformance cases, regenerating PHP
  fixtures in the pinned environment, reading a fixture diff, recording a difference from PHP, or
  updating parity.toml rows. Ports only.
---

# PHP parity

PHP is the oracle. A port's tests compare its output with fixtures that the pinned PHP project
generated. The shared contract is in the kit's `parity/README.md`; each package keeps its own fixture
format.

## The pieces

| Path | What |
| --- | --- |
| `conformance/php/` | A Composer project that pins the upstream package (and Laravel) by lock file |
| `conformance/cases/` | Inputs: one case per call or scenario, each with a stable `id` |
| `conformance/fixtures/` (or `expected/`) | PHP's output, generated, committed, with provenance |
| the regeneration command | One command, named in `parity.toml` under `[regenerate]` |
| `parity.toml` | The pinned environment, the coverage matrix and the parity level |

## Write a case

1. Pick the matrix row it proves.
2. Add the case to `conformance/cases/<group>`, with a unique `id` that says what it checks
   (`limit-multibyte-ellipsis`, not `case-17`).
3. Cover the defaults, the boundaries, empty and huge input, and anything PHP's own tests check.
4. If the behaviour depends on the clock, randomness or the environment, fix it in the case (a frozen
   `now`, a seed, a locale).

## Regenerate

```sh
scripts/kit parity regenerate     # runs the command from parity.toml in the pinned image
scripts/kit parity check          # regenerates, then fails if the committed fixtures differ
```

When the check fails in CI, the log shows the first differences, and the run has an artifact,
`kit-parity-regenerated`, with the fixtures the pinned image produced: download it (`gh run download <run-id>
-n kit-parity-regenerated`) to see the difference, or to commit those fixtures when the change is intended.

Never edit a fixture by hand. The pinned image (by digest) is the normative environment; a local PHP
may differ, and a fixture generated outside the image is not committed.

Each fixture set carries provenance: the PHP version, the package versions and the generator. Keep it.

## Read a diff

When regenerated fixtures differ from the committed ones:

- **Your Rust or Go change is right and the case is new:** commit the new fixture.
- **PHP's output changed** (a re-pin): the `track-upstream` skill. A change in output is breaking for the
  port (the `versioning` skill).
- **The diff is noise** (timestamps, ordering, random values): the case is not deterministic. Fix the
  case, not the fixture.

## Record a difference

A port may differ from PHP only on purpose: a security fix, a type-system improvement, a platform
limit. For each one:

1. Set the matrix row to `diverged` with a `reason`.
2. Describe it in the README's "Differences from PHP" and in the docs.
3. Keep a test that shows the port's behaviour and, when practical, a fixture showing PHP's.

A reviewer who didn't write the port accepts the reason (`review-port`).

## Update `parity.toml`

- A row becomes `covered` only with tests that exist and fail if the behaviour breaks. Name the specific
  test or case: `crates/core/tests/limit.rs::multibyte_ellipsis`, `conformance/cases/str.json#limit-multibyte`.
  One file named by every row proves nothing.
- Update `fixtures` (the case count) and `verified` (the date the full set last passed in the pinned
  image).
- Run `scripts/kit oss-check`: it validates the file and recomputes the level the matrix supports.
- Run `scripts/kit readme` to regenerate the README's parity table.

## Shared fixtures between ports

When a Rust and a Go port share one fixture set, one repository owns it and is the only one that
regenerates it. The other port (the follower):

1. sets `[fixtures] source = "github.com/bowerbird-si/<owner>@<commit>:<path>"` and `path` (its local
   copy) in `parity.toml`;
2. runs `scripts/kit parity sync` to copy the fixtures at that commit; it never edits the copies;
3. runs its own conformance tests against them.

`kit ci` checks that the copy equals the owner's files at the pinned commit. Ask the owner for format
changes.
