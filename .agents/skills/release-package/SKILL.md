---
name: release-package
description: >-
  Release a bowerbird-si package to crates.io or as a Go module tag. Use when a maintainer has
  decided to release. Covers setup, version and changelog, dispatch, trusted publishing, recovery,
  attestations and the docs site update.
---

# Release a package

A maintainer starts the release after the release PR is merged and CI is green. The
`versioning` skill has the policy for bumps, backports, yanks and retractions.

## 1. Set up once

Run `scripts/kit release --setup` to check GitHub and crates.io. Add `--apply` to create the
missing environment and rulesets. Run it again with repository admin access to check the
effective settings.

- The default `main` ruleset requires the GitHub Actions `kit / kit ci` check on the commit
  being pushed, blocks force pushes and deletion, and has no bypass actors. Keep the
  reviewed PR in the process when fast-forwarding a green commit. Setup reports classic
  branch protection and ruleset settings, including any required reviews and bypass actors.
  It also reports whether GitHub immutable releases are enabled when the API exposes it.

- The `release` environment allows `main` and any [protected support branches](support-lines.md). It has no required reviewers.
  Release runs don't check this, so run setup again after changing or recreating the environment.
- If the repository or organisation limits which actions may run, every action and reusable
  workflow the package's workflows use must be allowed, including those inside the kit's reusable
  workflow, at the exact pinned commit when the policy lists commits. A workflow that uses a blocked
  action fails at startup, before any job runs: `release.yml` can't release, and CI can't report its
  required check. Setup checks this and prints each missing entry; ask the administrator who controls
  the effective policy to add it. When `kit upgrade` changes a pinned action, the kit's changelog says
  so: update the allowlist before the next release.
- The active tag ruleset blocks updates and deletions of release tags without bypass.
  GitHub does not let the built-in Actions token bypass a tag creation restriction. Enforcing
  automation-only creation requires an installed release app with a separate creation ruleset.
- For a Go package, anyone with write access to the repository can publish a module version
  by creating a tag. Grant write access only to people trusted to release.
- On each existing Rust crate, configure Trusted Publishing for the repository owner and name,
  the workflow filename `release.yml` and the environment `release`. Enable Trusted Publishing
  Only. Confirm the configuration in the crate's settings.
- Give every crate a GitHub team owner and two named owners with a recovery path.

## Patch an older line

Check the support dates in `SECURITY.md` on `main`. Follow [support branch setup](support-lines.md)
to protect and create `release/X.Y` at the last tag of that line. Keep the same crates.io trusted
publisher, workflow filename and environment. Bootstrap stays on `main`.

1. Branch from `release/X.Y`, upgrade the kit on the working branch and backport the fix.
   Fetch all tags. Run `scripts/kit release --line X.Y --apply`, then `scripts/kit readme`.
   The kit compares against the last stable tag of that line and permits only its next patch.
2. Review the release PR against `release/X.Y`. Fast-forward the green commit and finish setup.
   Keep the branch at that commit throughout the run.
3. Dispatch with `gh workflow run release.yml --ref release/X.Y -f version=X.Y.Z`.
   For recovery use the same branch and add `-f recover=true`. In the verification commands below
   replace both occurrences of `refs/heads/main` with that exact support ref.
4. Check the registry and the release assets. The GitHub release leaves Latest unchanged.
   Copy the dated entry into the changelog on `main` below the newer versions. Keep the docs
   catalogue on the newest line.

## 2. Prepare

For an original Rust workspace that opts in with `[package] independent_crates = true`, pass
`--crate NAME` when you prepare, verify or bootstrap the release. The kit uses that crate's
explicit manifest version and its own `CHANGELOG.md`. In the workflow inputs, set both version
and crate. Its tag is `NAME/vX.Y.Z`. Dispatch with
`gh workflow run release.yml --ref main -f version=X.Y.Z -f crate=NAME`. For recovery, add
`-f recover=true` to that same command. Re-run or recover the same crate, not the whole workspace.
Repository setup remains `kit release --setup --apply`, without a crate selector.

Check parity and README coverage claims for ports. For security-sensitive packages, update the
threat model, run fuzz targets, and have the release candidate reviewed independently: a `review-port`
audit and a security review, each by a maintainer or an agent that didn't author the changes. Record
both on the release PR. If either finds something it can't settle, a maintainer decides before the
release. Do an independent port or design
review for a first release and for 1.0.

Run `scripts/kit release` to see the proposed version and changelog. On the release branch,
run `scripts/kit release --apply` to update the manifests and changelog. The command moves
hand-written Unreleased entries into the dated section verbatim. It drafts entries from commits
only when Unreleased is empty. Review the release notes, including **Breaking:** markers and
before-and-after migration examples for breaking changes.
A first release's draft leaves out `fix:` commits, which fixed unreleased work; breaking fixes stay,
under Changed. A `Changelog: skip` trailer leaves a commit out of any draft without changing the version.
The command also updates the supported-versions table in `SECURITY.md`. When the release starts a new
minor or major line, set the previous line's end date by hand (the `versioning` skill).
`kit release --apply` also sets `[readme] listed = true` at the first release.
For apps with an image, it updates versioned image references in the README and Markdown guides.
In the same pull request:

- set `[package] status` to `alpha`, `beta` or `stable` for the first release. The dated changelog
  section triggers the `oss-check` requirement.
- run `scripts/kit readme`.

Open a pull request titled `chore(release): vX.Y.Z`. Fast-forward it to `main` after CI passes.

## 3. Dispatch

```sh
gh workflow run release.yml --ref main -f version=X.Y.Z
```

- **Verify** checks the dispatched commit, manifests and dated changelog section. It runs
  `kit ci` and enforces the required bump. Rust packages run `cargo publish --workspace --dry-run`
  and verify the packaged archives. Go packages build a clean local consumer.
- **Tag** uploads a receipt with the run attempt, commit and checked crate or module names.
  Each annotated release tag points to the verified commit and records the receipt artifact ID
  and ZIP SHA-256. Go submodules have their own tags. Use a module path suffix of `/vN` from
  major version 2.
- **Rust upload** sends the verified `.crate` bytes in dependency order using a short-lived
  OIDC token after checking the tag receipt. **Go consumer** warms the public proxy and builds against the tagged modules
  without replacements on a fresh read-only runner. The consumer allows about 30 minutes for
  missing versions to become available through the public proxy.
- **Finalize** creates the GitHub release from the changelog and attaches the attested
  artifacts. The attestation subjects are the verified `.crate` files for Rust and the
  `source-vX.Y.Z.tar.gz` archive for Go, created by `git archive` from the checked dispatch
  commit on the finalize runner. Keep that commit at the tip of `main` until the run finishes.

### Application ports

Commit `Cargo.lock`. Set `[app] bin` to the crate with the executable of the same name.
Every crate publishes to crates.io. The `binaries` and `image` flags default to true.
The default targets are Linux x86-64 and arm64. Run `scripts/kit readme` after changing channels.
Release binaries and the image are built with the binary crate's default features; put everything users need in `default`.

In the binary manifest, list packaged files under `[package.metadata.kit]` as `runtime-assets`
and `asset-licences`, relative to the crate. Include them in the crate's Cargo package.
Verify installs the packaged binary at its MSRV with `cargo install --locked`. It uses
the verified sibling archives as a local Cargo source before they exist on crates.io.
Set `smoke-args` there and document the command if `--version` does not apply.
Verify tests the shipped GNU Linux binaries against Ubuntu 24.04, using pinned QEMU for arm64.

For an image, pin the Dockerfile frontend and external image sources by digest. Write image flags
as literal, unquoted values. Use script files for multiline commands instead of heredocs.
Verify adds the executable and bundled files to `/opt/app` and exports the OCI index. The image
publishing job uses checksum-pinned ORAS to copy the image and push its attestation to GHCR. It
refuses to overwrite a different version-tag digest.
GHCR does not offer a conditional tag write. Do not write the same tag outside this workflow.
The first push creates a private GHCR package. Finalize checks that the version tag can be pulled
anonymously. If the check fails because the package is private, an organisation owner sets its
visibility to Public in the package settings and re-runs the release with `recover=true`. Recovery
also checks the public tag before reporting that all channels are already published.

Recovery uses the original crate bundle, binary archives and OCI layout. It checks every enabled
channel, including the image's GHCR attestation. It can finish a missing upload, image push or
attestation. It will not replace conflicting bytes. Recovery still requires every crate to be
published. To recover an image release, keep the image channel enabled on the dispatch branch.
Keep the original artifacts until the release is complete.

## 4. Bootstrap a new Rust crate

The workflow claims the verified tag before uploading. A crate name that has yet to be
published needs a short-lived `publish-new` token scoped to that name. Deliver the token
in a mode-0600 file. Follow the [crates.io guide](https://crates.io/docs/trusted-publishing).

Take `KIT_PIN` from `[kit].commit` in the package's `kit.toml` at the dispatched commit.
Set `PACKAGE_DIR` to the absolute package checkout path and `TOKEN_FILE` to the absolute
token file path. Set `VERSION` and `RUN_ID` to the dispatched version and GitHub Actions run ID.
Run from outside the package with `KIT_HOME` unset.

```sh
KIT_DIR=$(mktemp -d)
git clone --no-checkout https://github.com/bowerbird-si/package-kit.git "$KIT_DIR" &&
git -C "$KIT_DIR" checkout --detach "$KIT_PIN" &&
[ "$(git -C "$KIT_DIR" rev-parse HEAD)" = "$KIT_PIN" ] &&
python3 -I "$KIT_DIR/bin/kit" --root "$PACKAGE_DIR" release bootstrap \
  --version "$VERSION" --run-id "$RUN_ID" --token-file "$TOKEN_FILE"
```

Bootstrap downloads the exact receipt named by the annotated tag and checks its ZIP
digest against the tag. It requires a successful Verify job and a completed Tag job in the
attempt recorded in the receipt. A Tag job that failed after creating the verified tag is
accepted only if the receipt preparation and upload steps succeeded, the tag claim step
completed with success or failure, and the original receipt and bundle still pass all checks. Bootstrap verifies
the approved crate names and archive bytes before opening the token file. Pass `--artifacts DIRECTORY` to use a local copy of the crate
bundle. For a mixed workspace, bootstrap publishes new crates whose dependencies are
available. The workflow uploads existing crates with their trusted publishers. Alternate
bootstrap and workflow retries if dependencies cross between the two groups. Configure
Trusted Publishing for each new crate, enable Trusted Publishing Only and revoke the
bootstrap token. Re-run the workflow to finish publishing.

## 5. Resume and check

Merge nothing to `main` from dispatch until the release finishes: every job checks `main` against the
verified commit. If `main` moved anyway after the tag, finish with recovery (below).

Use **Re-run all jobs** before a tag is claimed if Verify and Tag ran in different attempts.
Once a tag exists, it can only be reused with the same commit, receipt ID and digest. Bootstrap
new crates from the original run. Use **Re-run failed jobs** after bootstrap to retain the
successful Verify and Tag outputs for downstream retries or further bootstrap passes. If Tag failed
after creating all required tags, use recovery instead. Prepare a new version if the tag's receipt
expires or is deleted.
If a crate uploaded and the GitHub release has yet to finalize, a retry skips that crate
after the index confirms the checksum and the version is available. Finalize can resume a
draft with matching notes and assets.

Check an unexpected checksum, tag or newer `main` before further release work. Fix a bad
release with a new version.

Check crates.io and docs.rs or pkg.go.dev. Update the supported lines and dates in
`SECURITY.md` for a breaking release. Update the pinned commit and status in the docs site
catalogue. When a port covers about 75% of its upstream package, a maintainer adds the community
port tracker entry; don't open that pull request from a package session.


## Recover a stopped release

Use recovery to finish a release when all required annotated tags exist and the tagged
commit is in the current `main` history. This includes a Tag job that failed after creating
those tags. Upgrade to a kit and release workflow that support this recovery path and merge
the changes to `main` if needed. Then run:

```sh
gh workflow run release.yml --ref main -f version=X.Y.Z -f recover=true
```

Recovery requires a successful Verify job and a completed Tag job (success or failure) in the
same original run attempt. If Tag failed, the job's step metadata must show successful
receipt preparation and upload and a completed claim step with success or failure. Each
tag must bind the original receipt by artifact ID and SHA-256.
Rust also needs the retained verified crate bundle. Recovery checks published versions against
their verified checksums and uploads only the missing versions of existing crates through trusted
publishing. New crate names still need bootstrap from the original run. If that run pinned a kit
that requires Tag to succeed, its pinned bootstrap command cannot bootstrap a failed Tag job.

Go needs all recorded module versions on the public proxy.
Each version must resolve to the tagged commit, using the proxy origin or, when origin fields
are missing, the checksum database's module ZIP hash. The clean consumer must also build.

Recovery creates no tags. For library releases, it stops if the GitHub release
is a draft or prerelease. A published stable release with matching notes and assets is a no-op after GitHub CLI
verifies provenance for every asset digest. It accepts SLSA build provenance for the tagged commit
or recovery provenance that matches the original receipt. An empty attestation lookup or a missing
matching statement reports the asset name and digest. A verifier failure or timeout reports that
provenance could not be verified and leaves recovery incomplete.

For a release finalized by recovery, verify each downloaded asset as follows, replacing
`OWNER/REPO` and `ASSET`. It carries a recovery statement, not SLSA build provenance, so a plain
`gh attestation verify` without `--predicate-type` reports that no attestations were found:

```sh
gh attestation verify ASSET --repo OWNER/REPO \
  --cert-identity https://github.com/OWNER/REPO/.github/workflows/release.yml@refs/heads/main \
  --source-ref refs/heads/main \
  --predicate-type https://github.com/bowerbird-si/package-kit/attestations/release-recovery/v1 \
  --format json
```

In the verified statement's predicate, compare `source.repository`, `source.commit` and `tag`
with the annotated release tag. Check `verification.run_id` and `verification.run_attempt`
against the original Verify and Tag jobs, and `verification.receipt` against the artifact ID
and ZIP SHA-256 in the tag message. Compare `signer.commit` with
`verificationResult.signature.certificate.buildSignerDigest` and `sourceRepositoryDigest`
from the same certificate. That commit is the recovery dispatch on `main`. The predicate's
`source.commit` can differ and must be an ancestor of the signer commit. In a checkout with
full history, check this with `git merge-base --is-ancestor SOURCE_COMMIT SIGNER_COMMIT`.
Normal releases continue to use SLSA build provenance.
