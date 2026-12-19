# GitHub sign-in for an organization

Limit GitHub sign-in to members of your GitHub organizations, and make GitHub the only way into an OxShelf
wiki.

BookStack doesn't have this feature; it's OxShelf's own. Without the settings on this page, GitHub sign-in
works exactly as before: it's one social driver beside the email and password form.

## What it does

- **An organization list.** You name one or more GitHub organizations. A GitHub sign-in then succeeds only
  for an active member of at least one of them. OxShelf checks this at every sign-in, for new and existing
  accounts alike, and refuses whenever GitHub doesn't clearly confirm the membership.
- **GitHub as the only sign-in.** You can turn off the email and password form, password reset,
  self-registration and invitations, and send people straight to GitHub.
- **A way back in.** If GitHub fails you, `oxshelf:sign-in-code` gives an operator a one-time code from the
  command line.

## Set up GitHub

Use an OAuth App or a GitHub App. Either way, the callback URL is
`<APP_URL>/login/service/github/callback`, and the app's client ID and client secret go into
`GITHUB_APP_ID` and `GITHUB_APP_SECRET`.

**OAuth App.** Create it under the organization's settings, in "Developer settings". With an organization
list set, OxShelf asks for the `read:org` scope as well as `user:email`. People see both on GitHub's
consent screen. If the organization restricts OAuth App access, an organization owner must approve the
app. Until then GitHub won't confirm anyone's membership, and every sign-in is refused.

**GitHub App.** Scopes don't apply to GitHub Apps; permissions do. Give it:

- the organization permission **Members**, read-only;
- the account permission **Email addresses**, read-only.

Then install it on every organization in your list. Use the app's **client ID**, not its numeric app ID,
for `GITHUB_APP_ID`.

**SAML single sign-on.** If an organization enforces SAML SSO, people need an active GitHub SSO session for
it before they authorize the app, and again whenever they re-authorize it. Without that, GitHub doesn't
confirm the membership, and the sign-in is refused with a message that names single sign-on as a possible
cause.

**Find each organization's ID.** The list pins every organization by its numeric ID as well as its name.
GitHub frees an organization's old name after a rename, and the ID stops someone else's new organization
from inheriting your access under that name. Read the ID once:

```shellscript
curl -s https://api.github.com/orgs/acme-docs | grep '"id"'
```

## Configure OxShelf

| Key | Default | What it does |
| --- | --- | --- |
| `GITHUB_ALLOWED_ORGS` | unset | Comma-separated `<name>:<id>` pairs, at most 10: `acme-docs:1000001,acme-labs:1000002`. Names compare ignoring case. |
| `GITHUB_LOGIN_ONLY` | `false` | GitHub is the only way to sign in. |
| `GITHUB_ORG_RECHECK_MINUTES` | `480` | With a list, a session ends this many minutes after its membership check, however active it is. 5 to 10080. |
| `GITHUB_AUTO_REGISTER` | `false` | Creates an account at a person's first GitHub sign-in (with a list, only a member's), with the default registration role. |
| `GITHUB_AUTO_CONFIRM_EMAIL` | `false` | Marks the new account's email as confirmed. With a list, the address is always GitHub-verified. |
| `AUTH_AUTO_INITIATE` | `false` | In GitHub-only mode, `GET /login` goes straight to GitHub. |

OxShelf refuses to start when one of these is wrong:

- an organization name isn't a valid GitHub name, or an ID isn't a positive integer;
- `GITHUB_ALLOWED_ORGS` is set but empty, has more than 10 entries, or is set while GitHub sign-in isn't
  configured;
- `GITHUB_ORG_RECHECK_MINUTES` is outside 5 to 10080;
- `GITHUB_LOGIN_ONLY=true` without `AUTH_METHOD=standard`, without GitHub sign-in, with another social
  driver configured, or without `APP_KEY`.

[Troubleshooting](troubleshooting.md#github-sign-in-startup-errors) shows the exact messages. The
[Configuration](configuration.md#socialite-10-built-in-drivers) page lists every key.

## Recipe: a members-only reader

This sets up a private wiki that only your organization's members can read, with GitHub as the only way
in.

```dotenv
APP_URL=https://wiki.example.test
APP_KEY=base64:<32-byte-base64-key>
AUTH_METHOD=standard

GITHUB_APP_ID=<client-id>
GITHUB_APP_SECRET=<client-secret>
GITHUB_ALLOWED_ORGS=acme-docs:1000001
GITHUB_LOGIN_ONLY=true
GITHUB_AUTO_REGISTER=true
GITHUB_AUTO_CONFIRM_EMAIL=true
AUTH_AUTO_INITIATE=true

STORAGE_TYPE=local_secure_restricted
MCP_ENABLED=false
```

Then, in the wiki's settings:

1. **Public access off.** Under "Features & Security", leave public access disabled. With it on, anyone
   gets the guest role without signing in, and the organization list never comes into play.
2. **A read-only default role.** Under "Registration", set the default role to a role that can view
   content and nothing more. In particular, it shouldn't have the "Access system API" or MCP permissions.
   API tokens and MCP connections keep working after someone leaves the organization (see
   [When someone leaves](#when-someone-leaves)).
3. **Image storage.** `STORAGE_TYPE=local_secure_restricted` serves images only through the permission
   checks. With `local`, image files are public to anyone who has their URLs.
4. **MCP.** Leave `MCP_ENABLED=false` unless you need it. If you turn it on, grant MCP access only to roles
   that need it.

## First run

On a fresh install, the seeded administrator has no usable password. To take it over with your GitHub
account:

1. Start OxShelf with the settings above.
2. Create a sign-in code for the administrator and enter it at `/login/code` (see
   [The way back in](#the-way-back-in-sign-in-codes)):

   ```shellscript
   oxshelf oxshelf:sign-in-code --id=1
   ```

3. On "My account", connect GitHub. The organization check applies here too.
4. Change the account's name and email to your own.

From then on you sign in with GitHub. Members who sign in later get accounts with the default role, and
you give them other roles under "Users".

**A database migrated from BookStack** may still hold BookStack's seeded administrator account,
with its well-known default address and password. In GitHub-only mode that password can't be used, but turning the mode off
would make it work again. So OxShelf refuses to start in GitHub-only mode while that account still accepts
the default password. Run `oxshelf bookstack:create-admin --initial` to take the account over with your
own details, or delete it.

## What happens at sign-in

After GitHub sends the person back, and before OxShelf looks up or creates any account, it asks GitHub
about each listed organization in turn, and stops at the first confirmed membership. A membership counts
only when:

- GitHub answers successfully;
- the membership is active, not a pending invitation;
- the role is member or owner, not billing manager;
- the organization's ID and name both match your list;
- the membership belongs to the GitHub user who is signing in.

Every other answer refuses the sign-in: an error from GitHub, a rate limit, a timeout (10 seconds for the
whole check), or an answer OxShelf can't read. The person sees one of three messages:

| Message | When |
| --- | --- |
| The invitation is still pending | GitHub reports a pending invitation. Accept it on GitHub, then sign in again. |
| Not a member | GitHub reports no membership in any listed organization. |
| GitHub didn't confirm the membership | Anything else. Single sign-on, an app the organization hasn't approved, or a GitHub rate limit or outage can cause this. |

Each refusal adds an `auth_login_refused` entry to the audit log, with the GitHub user ID, the GitHub
username and the reason, and logs a warning. The entry is OxShelf's own; BookStack has no such audit
type: filter the audit log by that event name to see refusals. It doesn't trigger
webhooks, because anyone with a GitHub account can cause one.

OxShelf uses the GitHub access token only for these requests. It never logs, stores or shows the token.

## Who gets an account

- **Existing accounts** are matched by GitHub's numeric user ID, which a person can't change. There is no
  matching by email: an existing account gets GitHub sign-in only when its owner connects GitHub on "My
  account".
- **New accounts** are created at first sign-in only when `GITHUB_AUTO_REGISTER=true`. With an
  organization list, that's only for members. Without a list, any GitHub account qualifies, even in
  GitHub-only mode; OxShelf warns at startup about that combination.
  With a list, OxShelf takes the email from GitHub's list of the person's addresses: the one primary
  address, verified on GitHub. If there isn't exactly one, the sign-in is refused, and the person can fix it
  on GitHub. Without a list, the email is whatever GitHub sign-in returns, as before.
- **Allowed email domains.** If you restrict registration to certain email domains, the restriction applies
  to that address.
- **An email that's already taken** by an account without GitHub connected refuses the sign-in, as before.
  Its owner signs in another way (in GitHub-only mode, with a sign-in code) and connects GitHub.
- **MFA** works as for every other sign-in. A role that requires MFA asks for it after GitHub.

## GitHub as the only sign-in

With `GITHUB_LOGIN_ONLY=true`, the login page shows only "Continue with GitHub". With
`AUTH_AUTO_INITIATE=true`, `/login` sends people straight to GitHub, except right after they sign out or
when there's an error to read.

These routes answer `404 Not Found` for every method, before OxShelf reads the request:

| Route | What it did |
| --- | --- |
| `POST /login` | The email and password form |
| `/register` | Self-registration with a password |
| `/register/service/{driver}` | Explicit registration with a social account |
| `/password/email`, `/password/reset`, `/password/reset/{token}` | Password reset |
| `/register/invite/{token}` | Setting a password from an invitation |

Admins can't send or resend invitations, from the web or through the API. People can't disconnect GitHub
from their account, because that would lock them out. Email confirmation still works, because it never
signs anyone in.

Passwords already stored on accounts stay in the database, but nothing signs anyone in with them while the
mode is on. A signed-in member can still change their own password, which asks for the current one.
Admins can't create accounts by hand in this mode: new accounts come only from `GITHUB_AUTO_REGISTER` at a
person's first GitHub sign-in: with an organization list, only a member's; without one, anyone's. An
existing account without GitHub connected gets in once with a [sign-in code](#the-way-back-in-sign-in-codes)
and connects GitHub on "My account".
Sessions from before the mode end at their next request when an organization list is set.

## When someone leaves

Remove the person from the organization on GitHub. Their next sign-in is refused. What they already
have runs out like this:

- **A browser session** ends after `SESSION_LIFETIME` minutes without activity (default 120), or
  `GITHUB_ORG_RECHECK_MINUTES` after its membership check (default 480), whichever comes first.
  `SESSION_LIFETIME` alone isn't enough: it restarts with every request, so an active session would never
  end by itself.
- **A session from before the list was set** had no membership check. In GitHub-only mode it ends at its
  next request. Otherwise OxShelf can't tell it from a password session, and it lasts until it goes idle.
- **API tokens and MCP connections** aren't sessions. They keep working until you remove them.

To cut access off at once, remove the person from the organization, then do one of these in OxShelf:

- delete the user;
- remove their roles, their API tokens (on their user page) and their MCP connections.

## The way back in: sign-in codes

When GitHub is the only sign-in and GitHub itself is the problem (a lost app secret, an organization
setting, an outage), an operator with shell access gets in with a one-time code:

```shellscript
oxshelf oxshelf:sign-in-code --id=7
```

It takes the account's ID, as here, or its address with `--email=<email>`. It prints a code and the page to
enter it on, `<APP_URL>/login/code`:

- **It works once, within 15 minutes.** It's long, because it carries a full cryptographic signature:
  paste it, don't type it.
- **It never travels in a URL**, so it can't leak into proxy logs or link previews.
- **It signs the person out everywhere else**, and codes issued earlier for them stop working. A password
  change or reset, or an MFA reset, also cancels their outstanding codes.
- **MFA still applies.** If the MFA device is lost, run `oxshelf bookstack:reset-mfa --email=<email>` first.
  If the person's role requires MFA and they have none yet, they set it up, and then need a second code.
- **It needs `APP_KEY`.** Codes are signed with a key derived from it, and nothing is stored.
- **It exists only in GitHub-only mode.** Otherwise the page answers `404`, the command refuses, and the
  password form is the way in.
- **The page allows 30 attempts a minute** from one client.

With an organization list, a session started with a code ends on the same clock as a GitHub session,
`GITHUB_ORG_RECHECK_MINUTES` after sign-in. Without a list, there is no such clock.

## Limits

- **GitHub is the trust anchor.** Someone who takes over a member's GitHub account gets in. Require MFA on
  OxShelf roles that can do damage.
- **`read:org` reveals all of a person's organization memberships** to the app. OxShelf asks only about your
  listed organizations, and stores nothing about them.
- **GitHub's answers are tested against a stand-in.** OxShelf's tests use a fake GitHub API built from
  GitHub's documentation. Try a member, a non-member and a pending invitation on your own instance before
  you rely on it.
- **The gate controls sign-in only.** Public access, public image storage, API tokens and MCP connections
  are separate. The [members-only recipe](#recipe-a-members-only-reader) covers each one.
