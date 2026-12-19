# 0018: GitHub sign-in limited to organization members, and GitHub as the only sign-in

- **Date:** 2026-12-19
- **Status:** Accepted
- **Linear:** GIN-5573

## Context

OxShelf has GitHub sign-in as one of the ten Socialite drivers (ADR 0009 §6). It sits beside the email and
password form and reads `GITHUB_APP_ID`, `GITHUB_APP_SECRET`, `GITHUB_AUTO_REGISTER` and
`GITHUB_AUTO_CONFIRM_EMAIL`. The driver comes from `laravel-rust-socialite-providers` 0.2: scope
`user:email`, PKCE S256, and an email that is GitHub's primary verified address or none.

Operators who run a private wiki for one team on GitHub want two things that BookStack doesn't have:

1. Only members of their GitHub organization may sign in.
2. GitHub is the only way in: no email and password form, no password reset, no self-registration.

Today neither is possible:

- `GITHUB_AUTO_REGISTER=true` admits any GitHub account with the default role (threat model, residual M5
  risk "`*_AUTO_REGISTER` registers independently of `registration-enabled`").
- With `registration-restrict` set, auto-registration is refused for GitHub, because the driver reports no
  email-verified signal (`email_verified: None`).
- With auto-registration off, only accounts that linked GitHub earlier can sign in, and nothing checks
  whether that person still belongs to the organization.
- `SESSION_LIFETIME` is an idle timeout that slides with every request, so an active session never ends by
  itself.
- `AUTH_AUTO_INITIATE` covers only OIDC and SAML2, and only when no social driver is active.

This is a feature beyond upstream. It lives in OxShelf. The providers package is a port that follows its PHP
upstream, and it stays unchanged.

A read-only design review (Codex, before any code) found eleven problems in the first draft of this
record. All of them are folded in below: numeric organization IDs, the `role` field, direct registration in
GitHub-only mode, carrying the check through MFA, a sign-in code instead of a sign-in link, early route
closure, invites, a deadline for the whole check, strict integer parsing, email pagination, and the
prerequisites for a private wiki.

## Decision

### 1. Configuration

| Key | Default | Meaning |
| --- | --- | --- |
| `GITHUB_ALLOWED_ORGS` | unset | Comma-separated `<name>:<id>` pairs, for example `acme:1234567,acme-labs:7654321`. When set, a GitHub sign-in succeeds only for an active member of at least one of them. |
| `GITHUB_LOGIN_ONLY` | `false` | GitHub is the only way to sign in. Every password route is closed (§5). |
| `GITHUB_ORG_RECHECK_MINUTES` | `480` | With `GITHUB_ALLOWED_ORGS` set, a session ends this long after the membership check it rests on (§6). |
| `AUTH_AUTO_INITIATE` | `false` | Existing key. It now also applies in GitHub-only mode: `GET /login` goes straight to GitHub. |

**Why the numeric ID.** GitHub lets anyone register an organization's old name after a rename. A list of
names alone would then admit the members of whoever registered it. The operator reads the ID once, from
`https://api.github.com/orgs/<name>` (`"id"`), and the check requires both the name and the ID to match.
OxShelf never looks the ID up by itself.

Startup validation fails closed. OxShelf refuses to start when any of these is wrong:

- **`GITHUB_ALLOWED_ORGS`.** It's split on commas, and each entry is trimmed.
  - Each entry has the form `<name>:<id>`. The name is a GitHub login: 1 to 39 ASCII letters, digits and
    hyphens, with no leading, trailing or doubled hyphen. The ID is a decimal integer from 1 to
    `u64::MAX`, with no sign and no leading zero.
  - A key that is set but empty, an empty entry (`a:1,,b:2`), any other character, or more than 10 entries
    (counted before duplicates are removed) is an error.
  - Two entries with the same ID but different names are an error. Entries that are exact duplicates,
    ignoring ASCII case in the name, collapse.
  - Names are ASCII-lowercased once, at parse time. The lowercased name is the only text OxShelf puts in
    the API path, and the only form it compares against.
- **A list without an active GitHub driver** (`GITHUB_APP_ID`, `GITHUB_APP_SECRET` and `APP_URL`) is an
  error.
- **`GITHUB_LOGIN_ONLY=true`** requires `AUTH_METHOD=standard`, an active GitHub driver, no other active
  social driver, and a valid `APP_KEY`, which the sign-in code (§7) needs.
- **`GITHUB_ORG_RECHECK_MINUTES`** must be decimal digits for a number from 5 to 10080 (one week).
  Surrounding whitespace is ignored.

`GITHUB_LOGIN_ONLY` without `GITHUB_ALLOWED_ORGS` is allowed. Only accounts that already linked GitHub can
then sign in, plus anyone at all when `GITHUB_AUTO_REGISTER=true`. OxShelf logs a startup warning for that
last combination.

### 2. Scope and the GitHub side

With `GITHUB_ALLOWED_ORGS` set, OxShelf asks GitHub for `read:org` in addition to `user:email`
(`DriverConfig::with_scopes` merges them). Without the list, the scopes are unchanged.

The operator documentation covers both kinds of GitHub application:

- **OAuth App.** OxShelf requests `read:org`. If an organization restricts OAuth App access, an owner must
  approve the app for that organization. Until then GitHub doesn't confirm the membership, and the sign-in
  is refused.
- **GitHub App.** Scopes don't apply. The app signs people in with user access tokens. It needs the
  organization permission "Members: read" and the account permission "Email addresses: read", and it must
  be installed on every listed organization. `GITHUB_APP_ID` holds the app's client ID.
- **SAML single sign-on.** When an organization enforces it, people need an active SSO session for that
  organization at the moment they authorize the app. Otherwise GitHub doesn't confirm the membership.

### 3. The membership check

**When it runs.** It runs on every GitHub OAuth callback when the list is set, after the state, driver and
PKCE checks and the code exchange, and before anything else. That covers sign-in of a linked account,
linking GitHub to a signed-in account, and registration. An account that linked GitHub before the list
existed goes through it too. A callback that fails the state, driver or PKCE checks never reaches the
membership lookup and never touches an account.

**The request.** For each listed organization, in configured order, OxShelf sends
`GET https://api.github.com/user/memberships/orgs/{name}` with the access token. It stops at the first
membership it accepts. One monotonic deadline of 10 seconds covers every membership request and the
validation of its body. The deadline doesn't cover the code exchange or the driver's own `/user` and
`/user/emails` calls, which the providers transport bounds already. When the deadline passes, the
remaining organizations count as unanswered.

**What counts as a member.** OxShelf accepts a membership only when all of these hold:

- the status is `200`;
- the body parses into the typed shape: an object with `state`, `role`, `organization.login`,
  `organization.id` and `user.id`. Unknown fields are ignored. A duplicated known field, a wrong type, a
  `null` `user`, or an ID that isn't a non-negative integer fitting in `u64` fails;
- `state` is exactly `"active"`;
- `role` is exactly `"admin"` or `"member"`. GitHub also has `"billing_manager"`, which is refused, as is
  any other value;
- `organization.id` equals the configured ID, and `organization.login`, ASCII-lowercased, equals the
  configured name;
- `user.id` equals the `id` in the raw `/user` JSON from the code exchange. Both are compared as `u64`,
  without converting either to a string or a float.

**Why it refused.** When no organization was accepted, OxShelf reports one of three reasons:

| Reason | When | Message, in substance |
| --- | --- | --- |
| `pending` | At least one organization answered `200` with a valid identity, `state: "pending"` and a qualifying role. | Accept the invitation on GitHub, then sign in again. |
| `not_member` | Every listed organization answered `404`. | This GitHub account is not a member of an organization that may sign in here. If it is, ask an organization owner whether this app is approved. |
| `unverified` | Anything else: `401`, `403`, `429`, any other `2xx` (`204` included), `3xx`, `4xx` or `5xx`, a transport error, the deadline, or a `200` body that fails the checks above (a billing manager included). | GitHub didn't confirm the membership. Single sign-on, an app that isn't approved, or a GitHub rate limit or outage can cause this. Try again, or ask an organization owner. |

The statuses can't tell SSO, app restrictions and rate limits apart. GitHub documents `403` or `429` for
both rate limits, and the transport doesn't expose headers such as `X-GitHub-SSO`. So OxShelf doesn't
guess the cause. An incomplete search never gives a definitive `not_member`.

**What a refusal does.**

- It flashes the message and redirects to `/login`. The flashed error stops auto-initiation, so a refusal
  can't loop through GitHub. A signed-in member who was linking GitHub goes back to "My account" instead,
  where the message shows.
- It records an `auth_login_refused` activity in the audit log, with the detail
  `github; (<github user id>) <github login>; <reason>`. The actor is the OxShelf account linked to that
  GitHub user if there is one, and the guest user otherwise. This activity type is OxShelf's own, not
  BookStack's. It is audit-only: anyone with a GitHub account can cause one, so it reaches no webhook or
  activity listener, and `ActivityType::all()` (BookStack's catalog, used for webhook events) leaves it
  out. The legacy audit page's event picker lists it when an organization list is set; on the default audit
  page, the audit log is filtered by typing its event name.
- It logs one `warn` line with the same fields.
- It changes nothing else. It doesn't end the person's other sessions or revoke their API tokens, because
  the cause may be a GitHub outage.

### 4. Verified email and account creation

- **Matching stays by GitHub user ID.** An existing account is found through
  `social_accounts (driver, driver_id)`, where `driver_id` is GitHub's numeric user ID, which never changes.
  There is still no linking by email (threat model T23). Signing in to a linked account doesn't look at
  email at all.
- **The email comes from OxShelf's own lookup.** With the list set, registration takes the email from
  `GET https://api.github.com/user/emails?per_page=100`, under its own 10-second deadline.
  - The answer must be a JSON array of objects. Typed parsing applies, as in §3.
  - Exactly one entry may have `primary: true`, and it must have `verified: true` and an `email` that is a
    non-empty string of at most 191 characters containing `@`, with no surrounding whitespace.
  - No primary entry, more than one, an unverified primary, a failed request, or 100 entries (the page
    size, so in practice exactly 100) refuses the registration. A full page means the list may continue on another page, and GitHub's
    `Link` header isn't visible through the transport.
  - The driver's own `email` field must be absent, or equal to that address ignoring ASCII case. Otherwise
    the registration is refused, because the two lookups disagree.
- **That address counts as verified by the provider.** The same validated address goes to the
  `registration-restrict` domain check and into the new row, inside the registration transaction that
  already rejects an existing email. The old refusal for a missing verified signal no longer applies to
  GitHub when the list is set. `GITHUB_AUTO_CONFIRM_EMAIL=true` can confirm the address.
- **An existing account with that email** that hasn't linked GitHub is refused as today
  (`error_user_exists_different_creds`). Its owner signs in another way and links GitHub on "My
  account": with a password, or in GitHub-only mode with a sign-in code (§7).
- **New accounts get the default registration role**, as today. MFA and role enforcement work through
  `LoginService::login` exactly as for every other social sign-in.
- **Without the list, behaviour is unchanged**, including the `registration-restrict` refusal for GitHub.

This settles the residual risk on auto-registration for GitHub. With the list set, `GITHUB_AUTO_REGISTER`
admits only active members of the listed organizations, with GitHub-verified addresses. For other drivers,
and for GitHub without the list, the residual risk stays as it is.

### 5. GitHub as the only sign-in

With `GITHUB_LOGIN_ONLY=true`:

- **The login page** gets an explicit `github_only` flag. It shows only "Continue with GitHub": no
  password form, no "Forgot password?", no registration link. With `AUTH_AUTO_INITIATE=true`, `GET /login`
  redirects to `/login/service/github`, except when an error is flashed, or with
  `?prevent_auto_init=true`, which logout adds.
- **Closed routes.** These answer `404` straight after mount and path normalization, before the body is
  parsed, before CSRF, before the throttle, and before any mail is sent. That holds for every method,
  `HEAD` and method overrides included:
  - `POST /login` (`GET /login` stays open);
  - `/register` (the email form);
  - `/register/service/{driver}`, which starts an explicit social registration. A `register` callback
    action left in a session from before the mode changed is refused as well;
  - `/password/email`;
  - `/password/reset` and `/password/reset/{token}`;
  - `/register/invite/{token}`.
- **Account creation** happens only through `GITHUB_AUTO_REGISTER` on the sign-in callback.
- **Invitations.** Admins can't issue or resend invitations: the web form and `POST /api/users` with
  `send_invite` are refused, and no mail is sent.
- **Detaching GitHub** from "My account" is refused, because it would lock the person out.
- **Email confirmation routes** stay open. They confirm an address and never sign anyone in.
- **Passwords become inert.** Passwords already on accounts stay in the database, but no route accepts a
  password for sign-in. Turning the mode off makes them usable again.
- **No default credentials.** A fresh OxShelf install seeds its administrator with an unusable placeholder
  password (`!`). A database migrated from BookStack may still hold BookStack's seeded administrator
  account with its well-known default address and password. That password is inert in this mode, but turning the
  mode off would make it live. So in GitHub-only mode, startup checks that account. When it still accepts
  the default password, OxShelf refuses to start and names the fixes: `bookstack:create-admin --initial`,
  which takes over the seeded account, or deleting the account.
- **First run.** The operator issues a sign-in code for the seeded administrator, signs in, links their
  own GitHub account on "My account" (the membership check applies), and updates the account's name and
  email. Members who sign in later get the default registration role. The operator documentation walks
  through this.

### 6. Session evidence and the re-check

`SESSION_LIFETIME` slides with every request, so a removed member who keeps working would never reach a
new sign-in. The session therefore carries **evidence** of how it began:

`AuthEvidence { user_id, kind: GithubOrg { github_user_id, org_id } | SignInCode, at }`

Here `at` is the Unix time of the membership check or of the code redemption.

**Where evidence comes from.**

- A GitHub callback that passed the check creates `GithubOrg` evidence.
- A redeemed sign-in code (§7) creates `SignInCode` evidence.
- If MFA or email confirmation stops the login, the evidence waits in the pending-login state. It moves
  into the final session when the login completes. Same-user session rotations carry it over: MFA
  completion, password change, and CSRF rotation. Evidence for a different user ID is dropped.

**Where it's enforced.** One shared function decides whether a session's actor is still valid. Every path
that turns a session cookie into a user calls it: page requests, cookie-authenticated API requests, the
metadata routes, and the pending-MFA resolver. The rules:

| Configuration | A session is ended when… |
| --- | --- |
| `GITHUB_ALLOWED_ORGS` set | its evidence is `GithubOrg` and `now >= at + GITHUB_ORG_RECHECK_MINUTES`. |
| `GITHUB_ALLOWED_ORGS` and `GITHUB_LOGIN_ONLY` both set | it has no evidence, or evidence for another user, or `now >= at + GITHUB_ORG_RECHECK_MINUTES`, whatever the kind. Sessions from before the mode, and code sessions, end on the same clock. |
| Neither | Nothing changes. |

An ended session behaves like any expired one: the person signs in again, and the check runs again. With
auto-initiation that is a redirect through GitHub. A pending MFA login whose evidence has expired is
cleared. In GitHub-only mode, with or without a list, so is a pending login started by any method other
than GitHub or a sign-in code, such as a password login begun before the mode was turned on.

**Limits.** A removed member keeps browser access until the earlier of the idle timeout and the re-check
time. **API tokens and MCP grants aren't sessions.** They keep working until the operator removes them. The
operator documentation gives the offboarding steps: remove the person from the organization, then in
OxShelf delete the user, or remove their roles, API tokens and MCP connections.

### 7. The way back in: `oxshelf:sign-in-code`

`oxshelf:sign-in-code --id=<id>|--email=<email>` prints a one-time code that is valid for 15 minutes, and
the page to enter it on, `<APP_URL>/login/code`. It doesn't depend on GitHub. The code never appears in a
URL, so it can't reach proxy access logs, `Referer` headers, browser history, link previewers, or the
Inertia page URL.

**Only in GitHub-only mode.** `GET` and `POST /login/code` answer `404` unless `GITHUB_LOGIN_ONLY=true`, and
the command refuses to issue a code otherwise. Outside that mode the password form is the way in, so the
route would only add surface.

- **The code** is base64url (no padding) of 69 bytes, which prints as 92 characters:
  - version byte `1`;
  - user ID (u32);
  - expiry (u64 Unix seconds);
  - the user's current security epoch (u64);
  - a 16-byte random nonce;
  - the full 32-byte HMAC-SHA256 tag over all of those.

  The key is `HKDF-SHA256(APP_KEY, info = "oxshelf sign-in-code v1")`. Nothing is stored. The code is meant
  to be pasted, not typed, and the tag isn't truncated. Forging one means guessing a 256-bit tag under a
  key derived from `APP_KEY`, which no throttle needs to make infeasible. The command fails without
  `APP_KEY`.
- **`GET /login/code`** renders a form. **`POST /login/code`** needs CSRF and goes through the auth throttle
  under its own scope, `sign-in-code`: at most 30 attempts per client per minute. That limits noise, not
  guessing. It then:
  1. decodes the code strictly: exact length, known version, base64url without padding;
  2. checks the tag in constant time, then the expiry;
  3. opens the domain transaction and locks the account row, the same way `reset_user_mfa` does. It
     checks the expiry again, requires the stored security epoch (absent counts as `0`) to equal the
     code's, and bumps it with a checked increment;
  4. after the commit, signs in through `LoginService::login` with the method `sign_in_code`, bound to the
     committed epoch. A concurrent epoch change, such as an MFA reset, invalidates the new session at its
     next restore. MFA applies, and the `auth_login` activity records the method.
- **One use.** Bumping the epoch makes the code single use and ends the user's other sessions. Codes
  issued at the same epoch are siblings: redeeming one invalidates the rest. A code consumed by a login
  that then fails after the commit is spent; the operator runs the command again.
- **Revocation.** Every password write advances the epoch in the same transaction: a reset, an accepted
  invitation, an admin replacing it, `bookstack:create-admin --initial`, and a member changing their own.
  The session that made the change, on "My account" or an admin's own user page, is rebound to the new
  epoch. So do an MFA reset and a redeemed code. Each one revokes the account's
  outstanding codes.
- **MFA.** If the device is lost, the operator runs `bookstack:reset-mfa` first. If the user's role
  requires MFA and they have none, enrolment ends the pending login, as it does for every sign-in method,
  so the operator issues a second code after enrolment.
- **Failures.** A wrong, expired or spent code shows one generic message, and the form is never refilled
  with the code.
- **It skips the organization check on purpose.** It is for operators, and running the command needs shell
  access and `APP_KEY`.

### 8. The access token

OxShelf reads `SocialUser.token` only to build the `Authorization` header of the membership and email
requests. It never logs, stores, flashes or renders the token, and never puts it in the session or in an
error. Errors carry only status categories. The `SocialUser`, whose token is zeroized on drop, is dropped at
the end of the callback.

### 9. Prerequisites for a private wiki

The gate controls sign-in only. The operator documentation states what else a private wiki needs:

- guest access off (`app-public` unset): with it on, anonymous visitors get the guest role;
- `STORAGE_TYPE=local_secure_restricted` (or equivalent private storage), so that image files aren't served
  outside the permission checks;
- MCP off, or limited to roles that need it;
- a default registration role without the "access API" and MCP permissions, because API tokens and MCP
  grants outlive removal from the organization;
- offboarding that removes API tokens and MCP connections as well as organization membership.

The operator documentation has a "members-only reader" recipe that sets all of these together.

## Consequences

- **What it adds.** Operators can put OxShelf on the public internet behind GitHub organization
  membership, with no password surface.
- **New untrusted input.** OxShelf now parses GitHub's membership and email responses and the sign-in code.
  Each parser is a pure function with a fuzz target and a committed corpus.
- **GitHub is the trust anchor.** A compromised GitHub account that is still in the organization gets in.
  OxShelf MFA, enforced per role, is the second factor that stays under the operator's control.
- **Privacy.** `read:org` lets the application read all of a person's organization memberships. OxShelf asks
  only about the listed organizations and stores nothing about them.
- **Not checked live yet.** The behaviour against GitHub (SSO, access restrictions, GitHub Apps, billing
  managers, outside collaborators) follows GitHub's documentation and is tested against a fake API. The
  first live check happens on a private instance, with an app the operator registers.
- **Additive.** These are new optional keys whose defaults keep today's behaviour, a new activity type, a
  new route and a new CLI command. No migration. This is a patch release under the `0.x` policy.
