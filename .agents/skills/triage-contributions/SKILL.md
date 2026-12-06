---
name: triage-contributions
description: >-
  Handle outside issues and pull requests on a bowerbird-si package. Use when an issue or pull
  request comes from someone outside the maintainers: labelling, reproducing, asking for what is
  missing, reviewing a contribution against the standards, and closing politely.
---

# Triage outside issues and pull requests

People who take the time to report or contribute get a prompt, specific and friendly answer.

## Issues

1. **Is it security?** If an issue describes a vulnerability, don't discuss it in public. Thank the
   reporter, ask them to use private vulnerability reporting (Security tab), and hide or lock the
   details if needed.
2. **Reproduce.** Try the reporter's steps on the latest release and on `main`. For a port, check PHP's
   behaviour with the pinned PHP project: if the port differs from PHP, it is a parity bug.
3. **Label:** `bug`, `parity` (differs from PHP), `docs`, `enhancement`, `question`. Add `good first
   issue` when the fix is small and well described.
4. **Ask for what's missing** in one message: versions, a minimal reproduction, expected and actual
   output.
5. **Answer or close.** A question answered by the docs gets the link (and maybe a docs fix). A feature
   outside the package's scope is closed with the reason. A parity bug gets a conformance case first.

## Pull requests

Every kind of contribution is welcome, AI-assisted ones included. Judge the change, not how it was written.

Before approving a first-time contributor's CI run, review changes to workflows and to anything the build or
tests will execute (build scripts, test fixtures, generators). If a command's purpose is unclear, ask the
contributor.

Review against `STANDARDS.md` and `CONTRIBUTING.md`:

- CI passes (`kit ci`, including `oss-check`). Fork pull requests run with read-only permissions and no
  secrets; that is expected.
- One change per pull request, with tests. Ports: a conformance case and generated fixtures, never
  hand-edited ones.
- The title follows Conventional Commits; a breaking change has `!` and a changelog entry (the
  `versioning` skill).
- Docs updated when behaviour changes.
- New dependencies are justified.
- No personal data added to publisher copy. Contributors' own names in their commits are fine.
- Every pull request says what was checked and what happened. If it doesn't, ask, whoever or whatever
  wrote it. When merging, you may remove AI attribution from a commit message; keep the original author and
  every human co-author trailer.

Suggest changes concretely, with code where it helps. If you take over a stale pull request, keep the
contributor's commits and link their pull request from the changelog entry.

## Tone

Thank people. Be specific about what's needed. Close with a reason, never silently.
