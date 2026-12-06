# Skills

Agent skills for this repository. The kit's skills are vendored at the kit commit pinned in
`kit.toml` and replaced by `kit upgrade`; never edit them here. Add package-specific skills under
other names.

| Skill | What it is for | From |
| --- | --- | --- |
| [`adopt-kit`](adopt-kit/SKILL.md) | Bring an existing bowerbird-si repository onto the package kit, or take a newer kit release in a package. | kit |
| [`new-package`](new-package/SKILL.md) | Start an original (non-port) bowerbird-si package for Laravel for Rust or Laravel for Go. | kit |
| [`package-docs`](package-docs/SKILL.md) | Write and review the user documentation of a bowerbird-si package in docs/, in the format the docs site at oss.bowerbird.si publishes. | kit |
| [`php-parity`](php-parity/SKILL.md) | Prove a bowerbird-si port matches PHP. | kit |
| [`port-package`](port-package/SKILL.md) | Port a PHP (Laravel) package to Laravel for Rust or Laravel for Go in a bowerbird-si repository. | kit |
| [`readme`](readme/SKILL.md) | Write or review the README of a bowerbird-si package: the section order, the fixed badge row, the evidence sections (parity table, differences from PHP, benchmarks with method, counts), and the voice with its banned words. | kit |
| [`release-package`](release-package/SKILL.md) | Release a bowerbird-si package to crates.io or as a Go module tag. | kit |
| [`review-port`](review-port/SKILL.md) | Independently audit a bowerbird-si package before a release, as a reviewer who did not write it. | kit |
| [`track-upstream`](track-upstream/SKILL.md) | Follow a new release of the PHP package a bowerbird-si port is based on. | kit |
| [`triage-contributions`](triage-contributions/SKILL.md) | Handle outside issues and pull requests on a bowerbird-si package. | kit |
| [`upstream-contribution`](upstream-contribution/SKILL.md) | Report a gap or bug in Laravel for Rust, Laravel for Go or an upstream PHP package, or contribute a fix there. | kit |
| [`versioning`](versioning/SKILL.md) | Decide the version bump for a bowerbird-si package, write the changelog entry and migration note, deprecate an API, and design changes so they don't break. Use before every release, when a change might be breaking (API, defaults, output, MSRV, framework minor), and when removing or renaming anything public. | kit |
