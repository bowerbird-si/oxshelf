# 0009: M5 enterprise SSO (OIDC, SAML2, LDAP, Socialite) and MFA (TOTP, backup codes)

- **Date:** 2026-12-07
- **Status:** Accepted
- **Linear:** GIN-4910

## Context

OxShelf M1–M4 (`229299a`) covers the wiki domain, authorization, editors, search, media, the REST API, webhooks, notifications, exports, ZIP import, locales and themes against BookStack `v26.09.3` (`bf680915`). Authentication is still `AUTH_METHOD=standard` only. `Repository::session_user` refuses any account that has an `mfa_values` row or holds a role with `mfa_enforced = 1`, so MFA users can't sign in at all today. That fail-closed behaviour stays until M5a ships.

M5 ports BookStack's remaining authentication surface:

1. **MFA:** TOTP (`pragmarx/google2fa v9.1.0`, SHA-1, 6 digits, 30 s) and single-use backup codes. Enrollment, verification, removal, admin reset and per-role enforcement (`roles.mfa_enforced`).
2. **OIDC:** BookStack's own `league/oauth2-client 2.9.1` based flow (`app/Access/Oidc/*`) with discovery, PKCE S256, RS256 ID-token validation, userinfo fallback, group sync and RP-initiated logout.
3. **Socialite:** `laravel/socialite v5.30.0` plus the `socialiteproviders/*` packages for all 10 drivers in `SocialDriverManager::$validDrivers`: `google`, `github`, `facebook`, `slack`, `twitter`, `azure`, `okta`, `gitlab`, `twitch`, `discord`.
4. **LDAP:** `LdapSessionGuard` and `LdapService`, with system or anonymous bind, user search, user bind, recursive group resolution, StartTLS and LDAPS, and thumbnail avatars.
5. **SAML2:** `onelogin/php-saml 4.4.1` in strict mode: SP-initiated login, IdP and SP single logout, SP metadata, and the POST-to-GET ACS handoff.

The work goes through upstream source in `/tmp/bookstack-v26.09.3` rather than upstream documentation. The brief named middleware that doesn't exist in `v26.09.3`: there is no `CheckMfa`, `EnsureMfaSetup` or `PreventAccessForDemoUsers`. The real aliases in `app/Http/Kernel.php` are `mfa-setup` → `AuthenticatedOrPendingMfa`, `guard` → `CheckGuard`, `auth` → `Authenticate` and `guest` → `RedirectIfAuthenticated`. Demo mode is the controller method `preventAccessInDemoMode()`. OxShelf has no demo mode, so that check isn't ported.

## Decisions

### 1. Shared login gate, partial logins, and session handling (`M5-base`)

- **`LoginService::login(user, method)`** is the only path that turns any authenticated identity (standard, LDAP, OIDC, SAML2, social) into a session. It follows `LoginService.php:37-62`:
  - It rejects the `public` system user.
  - If the user awaits email confirmation (`registration-confirmation` or `registration-restrict` set and `email_confirmed = 0`), or needs MFA (`MfaSession::is_required_for_user` and the session isn't verified), it stores a **partial login** and returns `StoppedAuthentication`. The web layer turns that into a redirect to `/register/confirm` (if a confirmation was just sent), `/register/confirm/awaiting`, `/mfa/verify`, or `/login`. JSON requests awaiting confirmation get BookStack's `401` envelope.
  - Otherwise it clears the partial login, rotates the session ID and CSRF token, binds the M1 credential fingerprint, and records `auth_login` with detail `"<method>; <user log descriptor>"`.
  - BookStack also logs a likely admin into every session guard (`standard`, `ldap`, `saml2`, `oidc`, when the user has `users-manage` and `user-roles-manage`). OxShelf has one session principal, so that is a no-op, and `CheckGuard` decides route access by `AUTH_METHOD` alone.
- **Partial-login state (`MfaSession` / `PendingLogin`):** BookStack keeps the session key `auth-login-last-attempted` with the value `"<user_id>:<method>:<remember>:<unix_time>"` and an expiry of one hour (`LoginService.php:96-113`). OxShelf stores a typed `PendingLogin { user_id, method, started_at, credential_fingerprint }` in the server-side session with the same 3600 s expiry. OxShelf has no remember-me cookie, so the remember flag is dropped. `reattempt_login_for(user)` fails unless `user.id` equals the pending user ID, matching `LoginService.php:68-76`.
- **Verified marker:** `MfaSession::mark_verified(user)` corresponds to BookStack's `mfa-verification-passed:<id> = "true"`. OxShelf binds the marker to the user ID and the M1 credential fingerprint, so a password change or user deletion voids it.
- **Hardening beyond BookStack:**
  - The session ID and CSRF token rotate when a partial login is **entered**, as well as on completion. In BookStack, a fixated session that reaches the pending-MFA-setup state lets whoever holds that session enroll their own TOTP for the victim, because `AuthenticatedOrPendingMfa` admits the pending user.
  - The partial login is cleared on throttle lockout, logout, user deletion, and any credential change.
  - Session restore (M1 `session_user`) no longer fails closed on MFA. Instead it requires the verified marker whenever `MfaSession::is_required_for_user` is true **at restore time**. A role that becomes `mfa_enforced` therefore forces existing sessions back through `/mfa/setup` or `/mfa/verify`. BookStack only checks at login, so this keeps M1's stricter rule from threat-model T6.
- **`AUTH_AUTO_INITIATE`** follows `LoginService::shouldAutoInitiate`. It applies only when `AUTH_AUTO_INITIATE` is true, **no** Socialite driver is active, and `AUTH_METHOD` is `oidc` or `saml2`.
  - `GET /login` then renders `auth/login-initiate`. That page holds a hidden CSRF-protected `POST /oidc/login` or `POST /saml2/login` form and auto-submits it from a CSP-nonce script.
  - `?prevent_auto_init=true` (the exact string) suppresses this. Logout redirects to `/login?prevent_auto_init=true` when auto-initiation is active, and to `/` otherwise.
- **`CheckGuard`:**
  - `POST /login` is allowed for `standard` and `ldap`.
  - `POST /logout` is allowed for `standard`, `ldap` and `oidc`. OIDC logout itself lives on `/oidc/logout`.
  - `/oidc/*` requires `AUTH_METHOD=oidc` and `/saml2/*` requires `saml2`.
  - A wrong guard flashes `errors.permission` and redirects to `/`.
  - Socialite routes have **no** guard. Social drivers work alongside any `AUTH_METHOD`, as in BookStack.
- **Login validation:** `standard` requires `email` (an email address) and `password`. `ldap` requires `username` and `password` and accepts an optional `email`. The existing M1 sliding-window throttle covers `POST /login` for both.

### 2. Configuration (`OxShelfConfig`, `M5-base`)

- **All M5 keys are parsed once and redacted.** Every secret (`APP_KEY`, `LDAP_PASS`, `OIDC_CLIENT_SECRET`, `SAML2_SP_x509_KEY`, every `*_APP_SECRET`) lives behind typed secret-wrapper accessors that can't be formatted. The `Debug` output of `OxShelfConfig` and of every M5 settings struct prints `[REDACTED]` for those values. Typed errors name the key only, never its value. Key names are case-sensitive exactly as BookStack spells them, including `SAML2_IDP_x509`, `SAML2_SP_x509` and `SAML2_SP_x509_KEY`.
- **Core:**
  - `AUTH_METHOD`: one of `standard` (the default), `ldap`, `saml2`, `oidc`. Any other value is a config error.
  - `AUTH_AUTO_INITIATE`: default `false`.
  - `APP_KEY`: `base64:<44 chars>` or a raw 32-byte string, as in Laravel's `Encrypter::parseKey`.
    - If `APP_KEY` is set but malformed, that is a config error.
    - If `APP_KEY` is missing, MFA enrollment and verification and the SAML2 ACS handoff return a typed `EncryptionUnavailable` error instead of starting.
    - `oxshelf serve` warns at startup when `mfa_values` rows exist and `APP_KEY` is absent.
- **LDAP** (the `services.ldap` key set):
  - `LDAP_SERVER`: a bare `host[:port]` gets the prefix `ldap://`.
  - `LDAP_DUMP_USER_DETAILS`, `LDAP_DUMP_USER_GROUPS`.
  - `LDAP_DN` and `LDAP_PASS`: if either is unset, the system bind is anonymous.
  - `LDAP_BASE_DN`.
  - `LDAP_USER_FILTER`: default `(&(uid={user}))`. Both `{user}` and `${user}` placeholders are accepted.
  - `LDAP_VERSION`, `LDAP_ID_ATTRIBUTE` (default `uid`, `BIN;` prefix supported), `LDAP_EMAIL_ATTRIBUTE` (default `mail`), `LDAP_DISPLAY_NAME_ATTRIBUTE` (default `cn`, `|`-separated), `LDAP_FOLLOW_REFERRALS`.
  - `LDAP_USER_TO_GROUPS`, `LDAP_GROUP_ATTRIBUTE` (default `memberOf`), `LDAP_REMOVE_FROM_GROUPS`.
  - `LDAP_TLS_INSECURE`, `LDAP_TLS_CA_CERT` (a file or a directory), `LDAP_START_TLS` (defaults to `true` for `ldap://`, `false` for `ldaps://`; plaintext `ldap://` with `LDAP_START_TLS=false` is rejected), `LDAP_THUMBNAIL_ATTRIBUTE`.
- **SAML2:**
  - `SAML2_NAME` (default `SSO`), `SAML2_DUMP_USER_DETAILS`.
  - `SAML2_EMAIL_ATTRIBUTE` (default `email`), `SAML2_DISPLAY_NAME_ATTRIBUTES` (`|`-separated, default `username`), `SAML2_EXTERNAL_ID_ATTRIBUTE` (default: the NameID).
  - `SAML2_USER_TO_GROUPS`, `SAML2_GROUP_ATTRIBUTE` (default `group`), `SAML2_REMOVE_FROM_GROUPS`.
  - `SAML2_AUTOLOAD_METADATA`, `SAML2_ONELOGIN_OVERRIDES` (JSON).
  - `SAML2_IDP_ENTITYID`, `SAML2_IDP_SSO`, `SAML2_IDP_SLO`, `SAML2_IDP_x509`.
  - `SAML2_IDP_AUTHNCONTEXT`: default `true`, which requests BookStack's default context. A string is split on spaces. `false` disables it.
  - `SAML2_SP_x509` and `SAML2_SP_x509_KEY`. Setting `SAML2_SP_x509` turns on `authnRequestsSigned`, `logoutRequestSigned` and `logoutResponseSigned`.
- **OIDC:**
  - `OIDC_NAME` (default `SSO`), `OIDC_DUMP_USER_DETAILS`.
  - `OIDC_DISPLAY_NAME_CLAIMS` (`|`-separated, default `name`), `OIDC_EXTERNAL_ID_CLAIM` (default `sub`).
  - `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`.
  - `OIDC_ISSUER`: must start with `https://`.
  - `OIDC_ISSUER_DISCOVER`.
  - `OIDC_PUBLIC_KEY`: a `file://` path. Any other form fails key loading, as in `OidcJwtSigningKey.php:24-32`.
  - `OIDC_AUTH_ENDPOINT`, `OIDC_TOKEN_ENDPOINT`, `OIDC_USERINFO_ENDPOINT`.
  - `OIDC_END_SESSION_ENDPOINT`: default `false`, which disables RP-initiated logout. A string forces that URL. Any other truthy value uses the discovered endpoint.
  - `OIDC_ADDITIONAL_SCOPES` (comma-separated, trimmed, empty entries dropped), `OIDC_FETCH_AVATAR`.
  - `OIDC_USER_TO_GROUPS`, `OIDC_GROUPS_CLAIM` (default `groups`, dot-path through `Arr::get`), `OIDC_REMOVE_FROM_GROUPS`.
  - **OxShelf addition:** `OIDC_ALLOWED_ALGS`, a comma-separated list. The default is `RS256`, which is BookStack's only algorithm. Opt-in values: `RS384`, `RS512`, `PS256`, `PS384`, `PS512`, `ES256`, `ES384`. `none` and every `HS*` are rejected at config load.
- **Socialite (10 drivers).** Each driver reads `<P>_APP_ID`, `<P>_APP_SECRET`, `<P>_AUTO_REGISTER` and `<P>_AUTO_CONFIRM_EMAIL`, where `<P>` is `GOOGLE`, `GITHUB`, `FACEBOOK`, `SLACK`, `TWITTER`, `AZURE`, `OKTA`, `GITLAB`, `TWITCH` or `DISCORD`.
  - The upstream key is `*_AUTO_CONFIRM_EMAIL`, **not** `*_AUTO_CONFIRM`.
  - Driver-specific keys: `GOOGLE_SELECT_ACCOUNT` (sends `prompt=select_account`), `AZURE_TENANT`, `OKTA_BASE_URL`, `GITLAB_BASE_URI` (self-hosted GitLab).
  - The redirect URI is always `<APP_URL>/login/service/<driver>/callback`.
  - A driver is **active** when its client ID, its client secret and `APP_URL` are all PHP-truthy. That means none is missing, empty, `"0"` or `false`, matching the loose `in_array(false|null, …)` check in `SocialDriverManager.php:145`.
- **Boolean parsing (documented divergence):** M5 flags go through the existing strict `bool_setting`, which accepts `true`/`(true)`/`1` and `false`/`(false)`/`0` and rejects anything else at config load. BookStack differs in two ways. It tests `*_AUTO_REGISTER` and `*_AUTO_CONFIRM_EMAIL` with `=== true`, so `1` stays **off** there. It tests `*_USER_TO_GROUPS` with `!== false`, so `0` turns group sync **on**. OxShelf reads `1` and `0` as plain booleans and lists both differences in the M5 migration notes.

### 3. MFA storage: encrypted `mfa_values` envelope and one-way legacy reader (`M5-base`)

- **Schema:** the existing `mfa_values (id, user_id, method varchar(20), value text, created_at, updated_at)` table. `method` is `totp` or `backup_codes`. M5 adds no columns or tables, so the M0 migration-ledger match still holds.
- **Legacy BookStack format, read-only:** `MfaValue::setValue` calls Laravel `encrypt($value)`, which serializes by default (`serialize = true`), with `AES-256-CBC` and `APP_KEY`.
  - The stored `value` is `base64(json{"iv","value","mac","tag"})`.
  - `mac` is `hex(HMAC-SHA256(key, iv_b64 ‖ value_b64))`.
  - The plaintext is a PHP-serialized **string**:
    - TOTP stores `s:<n>:"<BASE32 secret>";`.
    - Backup codes store `s:<n>:"<json_encode($codes)>";`, for example `s:226:"["abcde-12345",…]";`.
  - `LegacyMfaReader` decodes this as follows:
    1. Bounded base64 and JSON parsing, at most 8 KiB.
    2. A constant-time MAC check (`subtle`) **before** decryption.
    3. AES-256-CBC with PKCS#7 padding.
    4. A **bounded parser that accepts only `s:<decimal byte length>:"<exactly that many bytes>";`** with no trailing bytes. It never runs PHP `unserialize`, never instantiates objects, and rejects every other PHP type tag (`O:`, `C:`, `a:`, `i:`, `b:`, `r:`, `R:`, …).
    5. Method-specific validation. TOTP accepts an RFC 4648 Base32 secret of 16 to 128 characters. Backup codes accept a JSON array of 0 to 16 strings matching `^[a-z0-9]{5}-[a-z0-9]{5}$`.
- **Forward-only OxShelf format:** `oxshelf-mfa:v1:<base64url(nonce ‖ ciphertext ‖ tag)>`.
  - The cipher is AES-256-GCM. The key is derived with HKDF-SHA256 from `APP_KEY`, using `info = "oxshelf mfa_values v1"`.
  - The associated data is `"<user_id>:<method>"`, so ciphertext can't be moved between users or methods.
  - The plaintext is JSON: `{"v":1,"secret":"…","last_step":<u64|null>}` for TOTP, and `{"v":1,"codes":[…]}` for backup codes.
  - A legacy row is rewritten in the new format on its first successful verification or update. This is **one-way**: once OxShelf rewrites a row, BookStack can no longer decrypt it. A rollback to BookStack needs MFA re-enrollment or an admin reset (`DELETE /settings/users/{id}/mfa`). The M7 upgrade CLI reports how many legacy and upgraded rows exist.
- **`BackupCodeService`:**
  - It generates 16 distinct codes from a CSPRNG in the form `[a-z0-9]{5}-[a-z0-9]{5}`. Uniqueness is checked **after** lowercasing. BookStack checks before `strtolower` (`BackupCodeService.php:16-18`).
  - Input is cleaned as `lowercase(replace(' ', '-', php_trim(input)))`, matching `BackupCodeService.php:60`. `php_trim` strips `" \t\n\r\0\x0B"`.
  - Matching compares against **every** stored code in constant time with no early exit. BookStack uses a loose `in_array`.
  - A matched code removes **every** matching copy (preventing duplicate legacy BookStack codes from being spent more than once) inside a transaction with a compare-and-swap on `mfa_values.value`, deduplicating remaining entries on v1 write so two concurrent requests can't both spend the same code.
  - Fewer than 5 remaining codes triggers the `auth.mfa_backup_codes_usage_limit_warning` flash.
- **`MfaVerificationLimiter`** follows `MfaVerificationLimiter.php`:
  - Keys are `mfa-attempt::user::<id>` and `mfa-attempt::request::<ip>`, each with a 60 s decay.
  - Each attempt increments both keys **before** checking them. The request is blocked when the user key reaches 6 hits or the IP key reaches 61, i.e. limits of 5 per user and 60 per IP per minute. The `+ 1` is on line 49.
  - When blocked, OxShelf clears the partial login and returns `429` with the `auth.mfa_throttle` notification (`seconds = 60`) and a redirect to `/login`.
  - A successful verification decrements both keys.
  - The limiter is an in-process bounded map keyed by user ID and the IP after trusted-proxy resolution.

### 4. MFA flows (`M5a`, needs published `laravel-rust-google2fa 0.1`)

- **Routes**, matching `routes/web.php:256` and `:325-337`:

  | Route | Middleware | What it does |
  | --- | --- | --- |
  | `GET /mfa/setup` | `mfa-setup` | Lists the user's methods |
  | `GET /mfa/totp/generate` | `mfa-setup` | Starts TOTP enrollment |
  | `POST /mfa/totp/confirm` | `mfa-setup` | Confirms TOTP enrollment |
  | `GET /mfa/backup_codes/generate` | `mfa-setup` | Generates a backup code set |
  | `POST /mfa/backup_codes/confirm` | `mfa-setup` | Saves the generated set |
  | `GET /mfa/verify` | `guest` | Shows the verification form |
  | `POST /mfa/totp/verify` | `guest` | Verifies a TOTP code |
  | `POST /mfa/backup_codes/verify` | `guest` | Verifies a backup code |
  | `DELETE /mfa/{method}/remove` | `auth` | Removes the user's own method |
  | `DELETE /settings/users/{id}/mfa` | `auth` + `users-manage` | Admin reset |

  `mfa-setup` admits a signed-in user, or a pending-login user whose MFA is required but who has **no** `mfa_values` yet (`isPendingMfaSetup`). Anyone else is redirected to `/login`.
- **TOTP:**
  - The generator is `laravel-rust-google2fa`, configured for SHA-1, 6 digits and a 30 s period. Verification uses google2fa's default `window = 1`, meaning ±1 step.
  - The `otpauth://` URL must match google2fa `getQRCodeUrl(setting('app-name'), user.email, secret)` byte for byte.
  - The QR code is an SVG from published `laravel-rust-qrcode`, rendered at BookStack's 192 px with margin 4, a white background and `rgb(32,110,167)` modules.
  - The setup secret lives in the server-side session under `mfa-setup-totp-secret` and is reused across reloads until confirmation.
  - **Hardening:**
    - New secrets are 32 Base32 characters (160 bits, following RFC 4226 §4) instead of google2fa's 16-character default. Legacy 16-character secrets still verify.
    - **Replay protection.** Verification runs directly against the `FOR UPDATE`-locked `mfa_values` row inside the transaction: a code is accepted only when it verifies against the locked secret at a time step strictly greater than the stored `last_step`, and the step is updated with a compare-and-swap. A code can't be used twice or cross a concurrent secret replacement. BookStack has no replay protection: it calls `verifyKey`, not `verifyKeyNewer`.
    - Codes are compared in constant time.
  - Input validation: TOTP `code` must be 4 to 12 characters and backup `code` 8 to 12 characters (`required|min|max`). Anything else is a `422`-style validation error back on the form.
- **Enrollment completion:**
  - TOTP and backup-code confirmation upsert the `(user_id, method)` row, record `mfa_setup_method` with the detail `totp` or `backup-codes`, and clear the session secret.
  - A signed-in user is then sent to `/mfa/setup`.
  - A pending-login user is sent to `/login` with `auth.mfa_setup_login_notification` and must sign in again, as in BookStack.
  - `POST /mfa/backup_codes/confirm` without generated codes in the session returns `500` with the plain-text body `No generated codes found in the session`.
- **Verification:**
  - `GET /mfa/verify?method=` uses the requested method when the user has it. Otherwise it defaults to the reverse-sorted first method, which puts `totp` before `backup_codes`.
  - On success, OxShelf marks the session verified, calls `reattempt_login_for` (which rotates the session and records `auth_login` with the **original** method), decrements the limiter, and redirects to the same-origin intended URL.
  - A TOTP verify for a user with no TOTP row returns a validation failure. BookStack throws a `TypeError` (500) there.
- **Removal and reset:**
  - `DELETE /mfa/{method}/remove` ignores unknown methods. Otherwise it deletes the user's own row, records `mfa_remove_method`, and redirects to `/mfa/setup`.
  - `DELETE /settings/users/{id}/mfa` deletes all of the target's rows, records `user_mfa_reset` and redirects to `/settings/users/{id}`.
  - **Hardening:** the reset also applies M1's administrator guard, so a non-admin `users-manage` actor can't reset an administrator's MFA. BookStack checks only `users-manage` (`UserController.php:216-227`). The reset also invalidates the target's other sessions, and session rotation verifies under the session store lock that the predecessor session is still live before persisting a rotated successor.
- **Views:** BookStack's `resources/views/mfa/{setup,totp-generate,backup-codes-generate,verify}.blade.php` and `mfa/parts/{setup-method-row,verify-totp,verify-backup_codes}.blade.php` are migrated to `.blade.html` through `oxblade`. The backup-code download link stays `data:application/octet-stream;base64,<codes joined by "\n\n">`. The `users/edit` and `my-account/auth` MFA sections are filled from `mfa_methods`.

### 5. OIDC (`M5b`, needs published `laravel-rust-oidc 0.1`)

- **Routes:** `POST /oidc/login`, `GET /oidc/callback` and `POST /oidc/logout`, all behind `guard:oidc`.
- **Login:**
  - Login sends an authorization request with scopes `openid profile email` plus `OIDC_ADDITIONAL_SCOPES` (deduplicated), `redirect_uri=<APP_URL>/oidc/callback`, and **PKCE S256**. The verifier is stored in the session as `oidc_pkce_code`.
  - The state is stored as `oidc_state = "<unix_time>:<state>"`.
  - **Hardening:** OxShelf also sends a random `nonce`, stores it next to the state, and requires the ID token's `nonce` to match. BookStack sends no nonce.
- **Callback:**
  - The callback pulls `oidc_state` (single use) and requires an exact match created within the last 180 s (`OidcController.php:44-53`).
  - The code is exchanged at the token endpoint with HTTP Basic client authentication (`HttpBasicAuthOptionProvider`) and a 5 s timeout.
  - On any failure, OxShelf flashes `errors.oidc_fail_authed` or the typed message and redirects to `/login`.
- **ID-token validation** follows `OidcJwtWithClaims` and `OidcIdToken`:
  - Structure: header, payload and a non-empty signature.
  - Signature: `alg` must be in `OIDC_ALLOWED_ALGS` (default `RS256`). Keys come from `OIDC_PUBLIC_KEY` or from discovered JWKS filtered to `kty=RSA`, `use=sig` (default) and `alg=RS256` (default).
  - **Hardening:** the token's `alg` must also match the selected key's `kty` and `alg`, so HS256 can't be verified with a PEM. A `kid`, when present, picks the key.
  - `iss` must equal the configured issuer exactly.
  - `aud` must contain the client ID **and** have exactly one value.
  - `azp`, when present, must equal the client ID.
  - `exp` must be present and `now < exp + 120`.
  - `iat` must be present and inside `[now - 86400, now + 120]`.
  - `sub` must be present and non-empty.
- **Discovery:**
  - Discovery fetches `rtrim(issuer,'/')/.well-known/openid-configuration`, requires `issuer` to match exactly, and caches the result for 15 minutes under `oidc-discovery::<issuer>`.
  - Configured or discovered token, authorization and userinfo endpoints must be `https://`.
  - **Hardening:** `jwks_uri` must also be `https://`. All server-side OIDC fetches (discovery, JWKS, token, userinfo) follow no redirects, time out after 5 s, require JSON or `application/jwt` responses, and stop at 64 KiB per response (256 KiB for JWKS).
  - The issuer is operator-trusted, so its endpoints may sit on private networks.
- **User details:**
  - The external ID comes from `OIDC_EXTERNAL_ID_CLAIM`.
  - The email comes from `email`.
  - The name joins the non-empty `OIDC_DISPLAY_NAME_CLAIMS` parts with spaces and falls back to the external ID.
  - Groups come from an `Arr::get` dot-path and keep string values only.
  - The picture is used only if it is a string starting with `http`.
  - OxShelf calls userinfo only when the ID token lacks a value (external ID, email, name, or groups while sync is on). A JSON userinfo response must have `sub` equal to the ID token's `sub`. An `application/jwt` response is validated as a signed JWT.
  - A missing email gives `errors.oidc_no_email_address`.
  - An already signed-in session gives `errors.oidc_already_logged_in`.
- **Account matching (exact BookStack parity + exact-byte uniqueness):** `RegistrationService::find_or_register` looks up **`users.external_auth_id` only**, using `utf8mb4_bin` plus `OCTET_LENGTH` and exact Rust byte equality (distinguishing trailing spaces despite MariaDB PAD SPACE collation), rejecting blank/whitespace-only IDs and failing closed if legacy duplicates exist. First-login registration and admin user writes serialize under `lock_domain` + `FOR UPDATE` so concurrent first sign-ins never create duplicate rows.
  - There is **no email-based linking**.
  - If no user has that external ID and the email already belongs to another account, registration fails with `errors.error_user_exists_different_creds`.
  - A new user gets a random 32-character password (unusable for standard login), `external_auth_id`, `email_confirmed = 0`, the default registration role, the `registration-restrict` domain check, and `auth_register`.
  - An existing user's name and email are **not** updated on later logins.
- **`OIDC_FETCH_AVATAR`:**
  - BookStack fetches the `picture` claim with no SSRF control and follows up to two 301 or 302 redirects (`UserAvatars.php:140-160`).
  - **Hardening:** OxShelf fetches through the M3 DNS-pinned `SsrUrlValidator`, checking every hop. It sniffs the result with `WebSafeMimeSniffer` and decodes it with `laravel-rust-image` under the M2 limits.
- **`OIDC_DUMP_USER_DETAILS`:**
  - BookStack returns the ID-token claims as JSON **before** signature validation (`OidcService.php:198` precedes `:203`).
  - **Hardening:** OxShelf dumps only after structure, signature, `iss` and `aud` checks pass. The dump holds claims only, never the access token, refresh token, ID-token string, client secret or PKCE verifier. The response is `Cache-Control: no-store`.
- **Logout (`POST /oidc/logout`):**
  - It pulls `oidc_id_token` from the session, runs the standard logout, and redirects to the end-session endpoint (when enabled) with `id_token_hint` and `post_logout_redirect_uri` set to the absolute default logout URL. The joiner is `&` if the endpoint already contains `?`.
  - The end-session endpoint is operator config or discovered, never request input.
- **Group sync:** when `OIDC_USER_TO_GROUPS` is set, `GroupSyncService::sync(user, groups, OIDC_REMOVE_FROM_GROUPS)` runs **before** `LoginService::login`.

### 6. Socialite (`M5b`, needs published `laravel-rust-socialite-providers 0.1`)

- **Routes:**

  | Route | Middleware | Notes |
  | --- | --- | --- |
  | `GET /login/service/{driver}` | none | Also used to link an account while signed in |
  | `GET /login/service/{driver}/callback` | none | |
  | `POST /login/service/{driver}/detach` | `auth` | |
  | `GET /register/service/{driver}` | `guest` | Also requires `ensureRegistrationAllowed`: `AUTH_METHOD=standard` and `registration-enabled` |

  The `{driver}` segment is trimmed and ASCII-lowercased. An unknown driver returns `404` (`errors.social_driver_not_found`). A known but inactive driver gives `errors.social_driver_not_configured`.
- **Protocols:**
  - The OAuth2 drivers keep Socialite's `state` in the session and compare it with `hash_equals` semantics, single use.
  - **Hardening:** PKCE S256 is enabled for drivers whose token endpoints accept it. The `laravel-rust-socialite-providers` matrix lists them.
  - BookStack's `twitter` config has no `oauth => 2` key, so Twitter stays **OAuth 1.0a**, with temporary credentials bound to the session. The companion crate must support this.
- **Callback:**
  - BookStack's session key `social-callback` holds `login` or `register` and is pulled once. A missing value gives `errors.social_no_action_defined`.
  - When the IdP returns both `error` and `error_description`, OxShelf shows `errors.social_login_bad_response`, with the HTML-escaped description.
- **Login callback matrix** (`SocialAuthService::handleLoginCallback`), matching `social_accounts` on `(driver, driver_id)`:

  | Signed in? | Matching `social_accounts` row | Result |
  | --- | --- | --- |
  | No | Yes | `LoginService::login(user, driver)` |
  | Yes | No | Attach the account and redirect to `/my-account/auth#social_accounts` |
  | Yes | Yes, this user | Error: `social_account_existing` |
  | Yes | Yes, another user | Error: `social_account_already_used_existing` |
  | No | No | `SocialSignInAccountNotUsed`, with registration instructions only when `registration-enabled` and `AUTH_METHOD` is neither `ldap` nor `saml2` |

  In the last case, if `<P>_AUTO_REGISTER` is on, OxShelf registers the user instead.
- **Registration** (`socialRegisterCallback`):
  - Registration rejects an already used `(driver, driver_id)` and **rejects any existing email**. There is no email auto-linking.
  - The name comes from the provider and falls back to the email's local part.
  - The user gets a random 32-character password, `email_confirmed = <P>_AUTO_CONFIRM_EMAIL`, the `registration-restrict` domain check and the default role. `auth_register` logs the social account. The new user is signed in with `method = driver`.
  - `<P>_AUTO_REGISTER` registers even when `registration-enabled` is off. That is BookStack behaviour and an operator opt-in.
  - **Hardening:**
    - `<P>_AUTO_CONFIRM_EMAIL` marks the email confirmed only when the driver reports a **verified** email, wherever the provider API exposes that signal. Otherwise the normal confirmation flow runs.
    - When `registration-restrict` is set, auto-registration also requires a verified provider email. An attacker can't claim an allowlisted domain with an unverified address.
- **`social_accounts` rows** (`SocialAccountRepo`):
  - `avatar` is always written as `''`. BookStack's `SocialAccount::$fillable` omits `avatar`, and its non-strict MySQL mode stores the implicit empty default. OxShelf runs strict SQL modes, so it writes the empty string explicitly.
  - `driver` is lowercased.
  - Detach deletes every row for `(user, driver)` and redirects to `/my-account/auth#social-accounts`. BookStack uses a hyphen here and an underscore on the attach redirect.

### 7. LDAP (`M5c`, needs published `laravel-rust-ldap 0.1`)

- **Login:** `AUTH_METHOD=ldap` sends `POST /login` through `LdapSessionGuard::attempt`:
  1. A system bind (`LDAP_DN` with `LDAP_PASS`, or anonymous).
  2. A subtree search under `LDAP_BASE_DN` with `LDAP_USER_FILTER`, where `{user}` and `${user}` are replaced by the username **with every byte hex-escaped**, as PHP `ldap_escape($value, '', 0)` does. That covers RFC 4515 metacharacters and more.
  3. Attributes requested: `cn`, `dn`, the ID attribute, the email attribute, the display-name attributes and the thumbnail attribute, with the `BIN;` prefix stripped from requested attributes.
  4. A user bind with the **server-returned** `dn` and the supplied password.
- **Matching and creation:** the user is matched on `external_auth_id = uid`.
  - `uid` comes from the ID attribute (hex-encoded when the attribute is `BIN;`) and falls back to the `dn`.
  - On first login, the user is created through `registerUser` with the LDAP email, falling back to the form `email`. If both are empty, OxShelf raises `LoginAttemptEmailNeeded`, which re-shows the form with `request-email`.
  - The name joins the display-name parts and falls back to `cn`, then to the first RDN value of the DN.
  - On every login, group sync runs when `LDAP_USER_TO_GROUPS` is set, and an avatar is attached only when the user has none.
- **Groups:**
  - Groups are read from the user's `LDAP_GROUP_ATTRIBUTE` values (DNs) and resolved **recursively** through each group's own `LDAP_GROUP_ATTRIBUTE` with `(objectClass=*)` base reads, skipping DNs already checked.
  - Each group DN becomes its first RDN value, exactly as `ldap_explode_dn($dn, 1)[0]` returns it, and the names are deduplicated.
  - **Hardening:** recursion stops at 32 levels and 1024 groups.
- **Transport:**
  - Encrypted transport is **mandatory**: `ldaps://` uses implicit TLS, and `ldap://` defaults to `LDAP_START_TLS=true`, which runs StartTLS and **fails the login** if it fails. Plaintext `ldap://` with `LDAP_START_TLS=false` is rejected as a configuration error; there is no cleartext mode or fallback.
  - `LDAP_TLS_CA_CERT` accepts a file or a directory (canonicalized).
  - `LDAP_TLS_INSECURE` disables certificate checks only by explicit opt-in, with a startup warning.
  - `LDAP_FOLLOW_REFERRALS` defaults to off. `LDAP_VERSION` is honored.
  - **Hardening:** an empty or whitespace-only password is rejected **before** any user bind, because an RFC 4513 unauthenticated bind would succeed. BookStack relies on the controller's `required` rule. DNs are never built from user input.
- **Thumbnails:** with `LDAP_THUMBNAIL_ATTRIBUTE`, the first value is stored as a `jpg` user avatar through `UserAvatars::assignToUserFromExistingData`.
  - **Hardening:** OxShelf caps the attribute at 1 MiB, sniffs it, and decodes it through `laravel-rust-image`. Failures are logged without the payload and the login continues, as in BookStack.
- **Dumps:** `LDAP_DUMP_USER_DETAILS` returns the JSON object `{details_from_ldap, details_bookstack_parsed}`. `LDAP_DUMP_USER_GROUPS` returns the five-stage group trace.
  - **Hardening:** binary attributes are shown as their byte length, never raw.

### 8. SAML2 (`M5c`, needs published `laravel-rust-saml2 0.1`)

- **Routes:** `POST /saml2/login`, `POST /saml2/logout`, `GET /saml2/metadata` (`text/xml`) and `GET /saml2/sls`, all behind `guard:saml2`, plus the two ACS routes:
  - `POST /saml2/acs` runs **without** session, error-sharing or CSRF middleware (`routes/web.php:362-366`). It needs a non-empty `SAMLResponse`. It stores `encrypt(SAMLResponse)` in the cache under `saml2_acs:<16 random chars>` with a **10 s** TTL and redirects to `GET /saml2/acs?id=<id>`.
  - `GET /saml2/acs` pulls the cache entry (single use) and the flashed `saml2_request_id`, then processes the response.

  The handoff lets the browser carry the `SameSite=Lax` session cookie on the top-level `GET`, which it would drop on the IdP's cross-site `POST`. OxShelf uses its cache with an `APP_KEY` AEAD envelope, an id from a CSPRNG over `[A-Za-z0-9]{16}`, bounded outstanding handoff caps (1024 entries / 16 MiB total, returning `503` when full), and periodic plus opportunistic expiry reclamation that leaves live `saml2_replay:` markers untouched.
- **AuthnRequest:** HTTP-Redirect binding to `SAML2_IDP_SSO`.
  - SP `entityId` is `<APP_URL>/saml2/metadata`, the ACS is `<APP_URL>/saml2/acs` (HTTP-POST), and SLS is `<APP_URL>/saml2/sls` (HTTP-Redirect).
  - NameID format is `emailAddress`.
  - The request is signed when `SAML2_SP_x509` is set.
  - `requestedAuthnContext` comes from `SAML2_IDP_AUTHNCONTEXT`.
- **Response validation** (php-saml `strict = true` parity, plus hardening):
  - XML is parsed with DTDs, external entities and processing-instruction expansion **disabled**, under depth, size and attribute-count limits.
  - The response needs exactly one `Assertion`. An `EncryptedAssertion` is decrypted only with `SAML2_SP_x509_KEY`.
  - The XML-DSig signature must cover the response or the assertion, by a same-document `Reference URI="#ID"` that resolves to **the element actually consumed**. That defends against XSW variants 1 to 8.
  - Exclusive C14N 1.0, with or without comments, matches the spec. Only the enveloped-signature and exc-c14n transforms are allowed.
  - Signatures are verified only against `SAML2_IDP_x509` or the metadata certificates, never against a `KeyInfo` certificate.
  - **Hardening:** SHA-1 signature and digest algorithms are rejected unless `SAML2_ONELOGIN_OVERRIDES` sets `security.rejectDeprecatedAlgorithm: false`, which also logs a startup warning. php-saml 4.4.1 accepts SHA-1 by default.
  - `Destination` and `Recipient` must equal the ACS URL. `Audience` must equal the SP entity ID. `Issuer` must equal `SAML2_IDP_ENTITYID`.
  - `NotBefore` and `NotOnOrAfter` are enforced on `Conditions` and `SubjectConfirmationData`.
  - `InResponseTo` must equal `saml2_request_id` when one is pending. IdP-initiated responses (no pending request ID) are accepted, as in BookStack.
  - **Hardening:** assertion IDs are stored until `NotOnOrAfter` and rejected on replay.
- **User details:**
  - The external ID is `SAML2_EXTERNAL_ID_ATTRIBUTE` or the NameID.
  - The email is `SAML2_EMAIL_ATTRIBUTE`, falling back to the NameID when it is a valid email.
  - The name joins the display-name attributes and falls back to the external ID.
  - Groups come from `SAML2_GROUP_ATTRIBUTE`, used only when it is an array.
  - A single-valued attribute collapses to a scalar, as in `simplifyValue`. **Hardening:** a multi-valued email or ID is a typed error. BookStack hits a `TypeError` there.
  - The session index is stored as `saml2_session_index` for logout.
  - A missing email gives `errors.saml_no_email_address`. An already signed-in session gives `errors.saml_already_logged_in`.
  - Matching and registration follow section 5: `external_auth_id` only, no email linking.
- **`SAML2_DUMP_USER_DETAILS`:** runs **after** signature validation, as in BookStack (`Saml2Service.php:352`). It returns `{id_from_idp, attrs_from_idp, attrs_after_parsing}`, never the raw XML, certificates or keys.
- **Logout:**
  - `POST /saml2/logout` redirects a guest to `/login`. Otherwise it builds a LogoutRequest to `SAML2_IDP_SLO` with the user's email NameID and session index. If the IdP has no SLO, it falls back to the local logout URL.
  - `GET /saml2/sls` validates the Redirect-binding signature over the **raw** query string, to keep ADFS lowercase percent-encoding working. It pulls `saml2_logout_request_id`, logs out locally, and redirects to the IdP-provided URL or the default.
- **`SAML2_AUTOLOAD_METADATA`:** fetches `SAML2_IDP_ENTITYID` as an `https://`-only metadata URL through DNS-pinned `SsrUrlValidator::get_bytes_https_only` (rejecting non-HTTPS initial URLs and any downgrade redirect to `http://` before connecting), under the hardened XML parser, a 1 MiB cap and a 5 s timeout. The result is cached and merged in BookStack's order: base, then SP details, then metadata, then overrides.
- **`SAML2_ONELOGIN_OVERRIDES`:** parsed into a **typed allowlist** of the php-saml settings OxShelf implements. Unknown keys, `strict: false`, `wantXMLValidation: false` and certificate-fingerprint validation (`certFingerprint`) are config errors.

### 9. `GroupSyncService` (`M5-base`, used by LDAP, OIDC and SAML2)

- Matching follows `GroupSyncService.php` byte for byte, with PHP ≥ 8.2 ASCII-only `strtolower` and PHP `trim` on `" \t\n\r\0\x0B"`:
  - Each IdP group name becomes `replace(' ', '-', php_trim(ascii_lower(name)))`.
  - A role with a non-empty `external_auth_id` is matched by splitting `ascii_lower(external_auth_id)` on commas **not** preceded by `\` (`/(?<!\\),/`). Each part is `php_trim`med and then has `\,` replaced by `,`. Spaces in role external IDs are **not** turned into hyphens, so an external ID containing a space never matches a normalized group name.
  - A role with an empty `external_auth_id` matches `replace(' ', '-', php_trim(ascii_lower(display_name)))`.
  - Every role takes part, including the `admin` and `public` system roles.
- With `*_REMOVE_FROM_GROUPS=true`, the user's roles are replaced by the matched set and then the default registration role is attached (`sync` + `attachDefaultRole`). Otherwise matched roles are added and none removed (`syncWithoutDetaching`).
- **Hardening:**
  - Comparison is strict byte equality. BookStack's loose `in_array` treats numeric strings as equal (`"010" == "10"`, `"1e1" == "10"`).
  - Lowercasing is ASCII only, never Unicode case folding.
  - Sync runs in one transaction with `JointPermissionBuilder` user-role rebuilds.
  - If a sync would remove the **last** administrator's `admin` role, it still applies (parity), but it is audited, logged as a warning, and covered by tests. See threat-model T24.

## Staged delivery plan (explicit dependency order)

| Stage | Branch / PR | Dependencies | Scope |
| --- | --- | --- | --- |
| `M5-base` | `feat/gin-4910-m5-base` | `main` (`229299a`) | ADR 0009, SPEC M5, threat model T19–T24. The M5 `OxShelfConfig` keys: `AUTH_METHOD`, `AUTH_AUTO_INITIATE`, `APP_KEY`, every `LDAP_*`, `SAML2_*` and `OIDC_*` key including `OIDC_ALLOWED_ALGS`, and all 10 Socialite drivers' `*_APP_ID`, `*_APP_SECRET`, `*_AUTO_REGISTER` and `*_AUTO_CONFIRM_EMAIL` plus the driver extras, all redacted in `Debug`. Also: `AppKeyEncrypter` (Laravel AES-256-CBC+HMAC reader and the OxShelf AES-256-GCM writer), the `mfa_values` repository with `LegacyMfaReader` and the forward-only envelope, `MfaSession` and `PendingLogin`, `MfaVerificationLimiter`, `BackupCodeService`, `GroupSyncService`, `SocialAccountRepo`, `RegistrationService::find_or_register` and `register_external`, the shared `LoginService::login` gate, `CheckGuard`, `AUTH_AUTO_INITIATE`, and the `session_user` change from MFA fail-closed to a verified marker |
| `M5a` | `feat/gin-4910-m5a-mfa` | `M5-base` and published `laravel-rust-google2fa 0.1` (plus `laravel-rust-qrcode 0.1`) | The full MFA flow: TOTP setup with the QR SVG, confirm and verify with replay protection, backup codes generate, confirm and verify, method removal, the admin `DELETE /settings/users/{id}/mfa`, `mfa_enforced` enforcement at login and session restore, the partial-login handoff, migrated `resources/views/mfa/*`, and the MFA sections of `users/edit` and `my-account/auth` |
| `M5b` | `feat/gin-4910-m5b-oidc-social` | `M5-base` and published `laravel-rust-oidc 0.1` and `laravel-rust-socialite-providers 0.1`; final integration check after `M5a` | OIDC (`POST /oidc/login`, `GET /oidc/callback`, `POST /oidc/logout`, RS256 by default with opt-in `OIDC_ALLOWED_ALGS`, PKCE S256 and a nonce, discovery and JWKS, userinfo, `OIDC_END_SESSION_ENDPOINT`, `OIDC_DUMP_USER_DETAILS`, `OIDC_FETCH_AVATAR` through `SsrUrlValidator`, group sync, `external_auth_id` matching). Socialite for all 10 drivers: `/login/service/{driver}`, `/callback`, `/detach` and `/register/service/{driver}`, auto-register and verified-only auto-confirm, the linking matrix, `login-form-oidc` and the social buttons |
| `M5c` | `feat/gin-4910-m5c-ldap-saml2` | `M5-base` and published `laravel-rust-ldap 0.1` and `laravel-rust-saml2 0.1`; final integration check after `M5a` | LDAP (`AUTH_METHOD=ldap`, `LdapService`, `LdapSessionGuard`, StartTLS and LDAPS, full-byte filter escaping, recursive group sync, the bounded JPEG thumbnail, email, display-name and external-ID attributes, both dump modes). SAML2 (`POST /saml2/login`, `POST /saml2/logout`, `GET /saml2/metadata`, `GET /saml2/sls`, `POST /saml2/acs` → `GET /saml2/acs` cache handoff, strict XML-DSig, C14N, XSW, XXE and replay checks, group sync, `SAML2_DUMP_USER_DETAILS`, `SAML2_AUTOLOAD_METADATA`, typed overrides), and `login-form-ldap`, `login-form-saml2` and `login-initiate` |

## Verification strategy

- **Unit and property tests (`M5-base`):**
  - `LegacyMfaReader` round-trips fixtures produced by pinned BookStack `v26.09.3` PHP `encrypt()` (TOTP secret strings and `json_encode` backup-code strings, generated once and committed as fixtures with a throwaway `APP_KEY`).
  - The reader rejects a tampered MAC (checked before decryption), bad padding, a length prefix that disagrees with the payload (short, long, multi-byte UTF-8), trailing bytes, every non-`s:` PHP type tag including `O:8:"stdClass":0:{}`, oversized envelopes, and wrong `APP_KEY`s.
  - Fuzz targets cover the envelope decoder and the `s:` parser.
  - `GroupSyncService` tests run a table taken from the PHP oracle: spaces, tabs, `\0`, upper and mixed case, hyphens, escaped commas (`a\,b`), trailing backslashes, non-ASCII case (`İ`, `K`), numeric-looking strings (`010` vs `10`), `admin` and `public` system roles, and both remove modes.
  - Backup codes: format, uniqueness after lowercasing, input cleaning, constant-time matching across all 16 codes, and concurrent double-spend under compare-and-swap.
  - Limiter boundaries: the 6th user attempt and 61st IP attempt are blocked, and success decrements.
  - Config tests cover every key, default, redaction (`Debug` never contains a secret value) and the strict boolean divergences.
- **Live MariaDB and MySQL 8.4 integration (all stages):**
  - Partial login → `/mfa/verify` → success. The session ID and CSRF token rotate on both entry and completion, and `auth_login` carries the original method.
  - Pending setup for an `mfa_enforced` role. Enforcement added to a live session forces re-verification.
  - The admin reset guard and session invalidation.
  - Legacy `mfa_values` rows copied from a BookStack-created database verify and are then upgraded to `oxshelf-mfa:v1:` with `last_step` set. The legacy ciphertext is never written back.
  - TOTP replay within the same step and the next one is rejected.
- **Mock IdPs (in-process `axum` test servers, no Docker):**
  - **OIDC:** discovery with an issuer mismatch, JWKS key filtering, `alg: none`, HS256 signed with the RSA public PEM, wrong `kid`, `aud` arrays of more than one value, an `azp` mismatch, `exp` and `iat` at ±120 s skew boundaries, a missing `sub`, a nonce mismatch, state reuse and a 180 s expiry, a PKCE verifier mismatch, signed JWT userinfo, userinfo `sub` mismatch, a redirect from a token or JWKS endpoint (refused), oversized responses, and an internal-IP `picture` URL (blocked by `SsrUrlValidator`). Also the RP-initiated logout URL shape.
  - **Socialite:** an OAuth2 mock per driver protocol family, plus an OAuth 1.0a mock for Twitter. Covers state CSRF, every cell of the linking matrix, auto-register when registration is disabled, verified versus unverified auto-confirm and `registration-restrict`, existing-email rejection, and the `avatar = ''` insert.
  - **SAML2:** a fixture IdP signing with test keys. Covers XSW 1–8 corpora, XXE and billion-laughs documents, comment-injection NameIDs (`user@evil.example<!---->.example.com`), wrong `Destination`, `Recipient` and `Audience`, `NotBefore` and `NotOnOrAfter` boundaries, `InResponseTo` mismatch, assertion replay, SHA-1 rejection, an `EncryptedAssertion` with and without the SP key, ACS cache expiry after 10 s and single use, and SLS raw-query signature verification with lowercase percent-encoding.
- **Mock LDAP:** an in-process LDAPv3 mock server, either from `laravel-rust-ldap` test support or from a workspace test helper. Covers anonymous and system binds, filter-escape vectors (`*`, `(`, `)`, `\`, NUL, `*)(uid=*`), empty and whitespace passwords (rejected before bind), StartTLS failure (the login fails, no plaintext fallback), LDAPS with a custom CA, recursive group cycles and the depth cap, `BIN;objectGUID` IDs, a missing email that triggers `request-email`, and thumbnails that are oversized, non-JPEG or valid.
- **Parity oracle:** each stage gets the pinned BookStack `v26.09.3` PHP conformance oracle for the `GroupSyncService`, `BackupCodeService`, `ldap_escape` and `ldap_explode_dn` tables, plus one independent read-only `gpt-6.2-astra` BookStack parity review and a full MySQL 8.4 GitHub CI pass before fast-forward merge.

## Consequences

- One `LoginService` gate means every identity source goes through the same MFA, email-confirmation, session-rotation and audit rules.
- `mfa_values` migration is one-way. Operators who might roll back to BookStack must plan MFA re-enrollment. M7's upgrade CLI reports legacy and upgraded row counts.
- The deliberate divergences are documented and tested:
  - `1`/`0` booleans.
  - Verified-only social auto-confirm.
  - Dumping OIDC claims after validation.
  - SHA-1 rejection in SAML2.
  - The admin MFA-reset guard.
  - TOTP replay protection.
  - The OIDC nonce.
  - The SSRF-guarded OIDC avatar fetch.
  - Strict group matching.

  Every one of them makes OxShelf stricter than BookStack. None accepts a credential that BookStack would reject.
- `M5b` and `M5c` build independently on `M5-base`, as `M4a` and `M4c` did on `M4-base`. The final integration checks after `M5a` prove that SSO logins hand off to MFA.
