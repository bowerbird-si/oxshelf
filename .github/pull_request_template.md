<!-- Title: Conventional Commits, for example "fix(config): keep the default length" or "feat!: rename verify". -->

## What and why

## What you checked

<!-- What you ran and what happened, for example `scripts/kit ci`; what you read; anything you're unsure about.
     Ports: the conformance cases you added. -->

## Checklist

- [ ] One change. A behaviour change has a test; a docs change says how it was checked.
- [ ] Docs updated if behaviour changed.
- [ ] Breaking change? Title has `!` and `CHANGELOG.md` has a **Breaking:** line under Unreleased.
- [ ] Ports: fixtures regenerated with the package's command, not edited by hand.
- [ ] `scripts/kit ci` passes (needed before merge, not before opening).
