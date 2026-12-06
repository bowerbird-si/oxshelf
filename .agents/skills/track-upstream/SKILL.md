---
name: track-upstream
description: >-
  Follow a new release of the PHP package a bowerbird-si port is based on. Use when the upstream
  package or Laravel releases: re-pin, regenerate fixtures, triage the differences, update
  parity.toml and decide the version bump. Ports only.
---

# Track a new upstream release

## 1. Check the licence, then read the release

First check the licence of the new release (Packagist and the licence files at its commit), before
anyone reads its code. If it changed, the rules in `STANDARDS.md` section 2 apply to the new version
before anything else: a port that may no longer translate code becomes an independent implementation.

Then read the upstream changelog and the diff between the pinned commit and the new release. List what
changed: new abilities, changed behaviour, removed abilities, changed defaults. For an independent
implementation (the `port-package` skill), only the spec writer reads the diff; it updates
`design/SPEC.md` and the cases, and the implementer gets only those changes.

If your port **follows** another port's fixtures (`[fixtures] source` points at another repository),
don't re-pin or regenerate: wait for the owner, then copy the owner's `[upstream]` package, version,
commit and licence into your `parity.toml`, move `source` to the owner's new commit, run
`scripts/kit parity sync`, run your tests and continue at step 4. Sync fails while `[upstream]` differs
from the owner's.

## 2. Re-pin (the fixture owner)

1. Update `conformance/php/composer.json` and run `composer update` for the package, in the pinned
   image, so the lock file pins the new version.
2. Update `[upstream]` in `parity.toml`: version, full commit SHA and, if it changed, the licence.

## 3. Regenerate and triage

```sh
scripts/kit parity regenerate
git diff --stat conformance/
```

For each changed fixture:

- **PHP's behaviour changed:** follow it in the port. Following a newly pinned PHP version that changes
  output is a breaking change for the port (the `versioning` skill), even when it looks like a fix.
- **A bug fix upstream** the port already had right: no code change; note it.
- **Noise:** make the case deterministic.

## 4. Update the matrix

- Add a `planned` row for each new ability.
- Remove rows for removed abilities only in a breaking release; deprecate first.
- Update `fixtures` and `verified`.

## 5. Release

Open one pull request: the re-pin, the fixtures, the code changes, the matrix, the changelog entry
("follows vendor/package 1.3"). Decide the bump with the `versioning` skill. If another port follows
your fixtures, tell it the new commit once your pull request is merged.
