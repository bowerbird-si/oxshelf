---
name: upstream-contribution
description: >-
  Report a gap or bug in Laravel for Rust, Laravel for Go or an upstream PHP package, or
  contribute a fix there. Use when a package needs something the framework doesn't provide, or
  finds a bug in the framework or the PHP package it ports.
---

# Contribute upstream

Fix things where they belong. A workaround in one package helps one package; a framework fix helps all.

## Framework gaps (`laravel/rust-framework`, `laravel/go-framework`)

1. **Search first:** open and closed issues and pull requests, and the framework's docs and changelog. A
   newer framework release may already have it.
2. **Write a focused issue:**
   - what an app or package needs to do, in general terms;
   - why the current API doesn't allow it, with a minimal example;
   - a proposed API, if you have one, kept small.
   Describe the need, not our package's internals. Don't mention unrelated projects.
3. **Offer a pull request** if the maintainers agree with the direction. Follow the framework's
   contributing guide, not ours.
4. **Meanwhile,** keep the package's workaround small and marked with a link to the issue, so it can be
   removed when the framework release lands.

## Bugs in the PHP package (ports)

1. Reproduce it with the pinned PHP project in `conformance/php`.
2. Report it upstream with the minimal reproduction.
3. The port keeps PHP's behaviour by default. If it deliberately differs (for example, for security),
   record the row as `diverged` with the reason (the `php-parity` skill).

## Courtesy

Upstream maintainers owe us nothing. Be brief, precise and patient, and close your issue when it's
resolved.
