# Signed webhooks, delivery logs, and watch digests

Authenticate outbound OxShelf webhooks with HMAC-SHA256 signatures and zero-downtime secret rotation, inspect retries live in `/settings/webhooks/{id}`, and batch page watch notifications into hourly or daily email digests.

## Signed webhooks

OxShelf preserves BookStack's exact webhook event JSON payloads (`event`, `text`, `triggered_at`, `triggered_by`, `triggered_by_profile_url`, `webhook_id`, `webhook_name`, optional `url`, and `related_item`) and adds optional cryptographic signing, rotation, retry tuning, and delivery history per webhook.

### Headers sent on every delivery

| Header | Always sent? | Format / purpose |
| --- | --- | --- |
| `X-OxShelf-Delivery` | Yes | Stable ULID shared across all retry attempts of one logical delivery for receiver-side idempotency/deduplication. |
| `X-OxShelf-Signature` | When signing secret configured | `t=<unix_timestamp>,v1=<hex_hmac_sha256>` (during rotation, emits `t=<unix>,v1=<new_hex>,v1=<old_hex>`). |

The HMAC-SHA256 digest is computed over the **exact UTF-8 HTTP request body bytes** prefixed by the ASCII timestamp and a literal dot:

```text
signed_payload = "<unix_timestamp>." || raw_http_body_bytes
v1 = hex_lowercase(HMAC-SHA256(secret, signed_payload))
```

### Secret storage, one-time reveal, and fail-closed signing

- **Encrypted at rest:** Primary and rotation-overlap secrets are encrypted with `APP_KEY` using HKDF-SHA256 + AES-256-GCM bound to `webhook:{id}` associated data in `oxshelf_webhook_secrets`.
- **Fail-closed delivery:** If `APP_KEY` is removed or any stored non-NULL primary or previous ciphertext fails decryption, the worker refuses to fall back to unsigned delivery and records a terminal failed attempt.
- **Atomic one-time secret display:** Generating or rotating a secret in `/settings/webhooks/{id}` (requires `settings-manage`) displays the `oxwhsec_…` secret **once** via a session-, user-, and webhook-bound AEAD-encrypted reveal file consumed atomically across processes (never stored in plaintext session files) and verified against the current DB primary secret before display.
- **Cross-origin redirect blocking:** Signed deliveries reject cross-origin redirects and method-changing `301`/`302`/`303` redirects before connecting to the redirect target so `X-OxShelf-Signature` can never leak to another origin. All hops remain DNS-pinned via `SsrUrlValidator`.

### Zero-downtime secret rotation

1. Open `/settings/webhooks/{id}` and click **Rotate secret**, choosing an overlap window between **1 and 168 hours** (default `24`).
2. Copy the new `oxwhsec_…` secret shown once and add it alongside the old secret in your receiver.
3. During the overlap window, OxShelf signs every delivery with **both** secrets (`t=<ts>,v1=<new>,v1=<old>`).
4. Once all receivers accept the new secret, click **Finalize rotation** (or wait for the overlap window to expire) to drop the old secret immediately.
5. Click **Revoke secret** to disable signing and return the webhook to unsigned mode.

## Verifying `X-OxShelf-Signature` in your receiver

Always verify against the **raw unparsed request body bytes**, enforce a replay window (default **300 seconds**), accept any matching `v1=` entry during rotation, and compare MAC bytes in **constant time**.

### Rust

```rust
use oxshelf_core::webhooks::{DEFAULT_REPLAY_WINDOW_SECS, verify_webhook_signature};

fn is_authentic(header: &str, raw_body: &[u8], secret: &str, now_unix: i64) -> bool {
    verify_webhook_signature(header, raw_body, secret, now_unix, DEFAULT_REPLAY_WINDOW_SECS)
}
```

### TypeScript / Node.js

```ts
import crypto from "node:crypto";

export function verifyOxShelfSignature(
  header: string,
  rawBody: Buffer,
  secret: string,
  toleranceSeconds = 300,
): boolean {
  if (!secret || toleranceSeconds < 0) return false;
  let timestamp: number | null = null;
  const signatures: string[] = [];

  for (const part of header.split(",")) {
    const idx = part.indexOf("=");
    if (idx === -1) continue;
    const key = part.slice(0, idx).trim();
    const value = part.slice(idx + 1).trim();
    if (key === "t") {
      if (timestamp !== null || !/^-?\d+$/.test(value)) return false;
      const parsed = Number(value);
      if (!Number.isSafeInteger(parsed)) return false;
      timestamp = parsed;
    } else if (key === "v1" && /^[0-9a-fA-F]{64}$/.test(value)) {
      signatures.push(value.toLowerCase());
    }
  }

  if (timestamp === null || signatures.length === 0) return false;
  const now = Math.floor(Date.now() / 1000);
  if (Math.abs(now - timestamp) > toleranceSeconds) return false;

  const expected = crypto
    .createHmac("sha256", secret)
    .update(`${timestamp}.`)
    .update(rawBody)
    .digest();

  return signatures.some((hexSig) => {
    const candidate = Buffer.from(hexSig, "hex");
    return candidate.length === expected.length && crypto.timingSafeEqual(expected, candidate);
  });
}
```

### Python

```python
import hashlib
import hmac
import time


def verify_oxshelf_signature(
    header: str,
    raw_body: bytes,
    secret: str,
    tolerance_seconds: int = 300,
) -> bool:
    if not secret or tolerance_seconds < 0:
        return False
    timestamp = None
    signatures = []
    for part in header.split(","):
        if "=" not in part:
            continue
        key, value = (s.strip() for s in part.split("=", 1))
        if key == "t":
            if timestamp is not None or not value.isascii():
                return False
            try:
                timestamp = int(value)
            except ValueError:
                return False
        elif key == "v1" and len(value) == 64:
            try:
                decoded = bytes.fromhex(value)
            except ValueError:
                continue
            if len(decoded) == 32:
                signatures.append(decoded)

    if timestamp is None or not signatures:
        return False
    if abs(int(time.time()) - timestamp) > tolerance_seconds:
        return False

    expected = hmac.new(
        secret.encode("utf-8"),
        f"{timestamp}.".encode("ascii") + raw_body,
        hashlib.sha256,
    ).digest()
    return any(hmac.compare_digest(expected, sig) for sig in signatures)
```

### Go

```go
package webhookverify

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"strconv"
	"strings"
	"time"
)

func VerifyOxShelfSignature(header string, rawBody []byte, secret string, tolerance time.Duration) bool {
	if secret == "" || tolerance < 0 {
		return false
	}
	var (
		hasTS      bool
		ts         int64
		signatures [][]byte
	)
	for _, part := range strings.Split(header, ",") {
		k, v, ok := strings.Cut(part, "=")
		if !ok {
			continue
		}
		k, v = strings.TrimSpace(k), strings.TrimSpace(v)
		switch k {
		case "t":
			if hasTS {
				return false
			}
			parsed, err := strconv.ParseInt(v, 10, 64)
			if err != nil {
				return false
			}
			ts, hasTS = parsed, true
		case "v1":
			if len(v) != 64 {
				continue
			}
			if decoded, err := hex.DecodeString(v); err == nil && len(decoded) == sha256.Size {
				signatures = append(signatures, decoded)
			}
		}
	}
	if !hasTS || len(signatures) == 0 {
		return false
	}
	now := time.Now().Unix()
	maxSkew := int64(tolerance / time.Second)
	var diff uint64
	if now >= ts {
		diff = uint64(now) - uint64(ts)
	} else {
		diff = uint64(ts) - uint64(now)
	}
	if diff > uint64(maxSkew) {
		return false
	}

	mac := hmac.New(sha256.New, []byte(secret))
	_, _ = fmt.Fprintf(mac, "%d.", ts)
	mac.Write(rawBody)
	expected := mac.Sum(nil)

	for _, candidate := range signatures {
		if hmac.Equal(expected, candidate) {
			return true
		}
	}
	return false
}
```

## Retries, response excerpts, and the delivery inspector

- **Retry policy:** Network/DNS/timeout errors and HTTP `408`, `429`, and `5xx` responses retry up to the webhook's configured `max_attempts` (`1..=10`, default `5`) with exponential backoff + jitter (or honoring `Retry-After` capped at `300 s`). HTTP `4xx` (other than `408`/`429`), SSRF/redirect blocks, and secret decryption failures are terminal and never retried.
- **Atomic bookkeeping:** Delivery attempts (`oxshelf_webhook_deliveries`), `webhooks.last_*`, and queue job acknowledgement commit in a single transaction, and recovered jobs check for an existing `succeeded` record for `(webhook_id, delivery_id)` before re-sending.
- **Opt-in sanitized response excerpts:** Response bodies are **not** stored by default. Enabling **Store response excerpt** on a webhook captures at most 512 control-character-sanitized characters on a best-effort short timeout after HTTP headers arrive (a stalled body can never convert a `200` or `4xx` into a retryable timeout).
- **Bounded retention and OxWire inspector:** Each webhook retains its newest **100** delivery attempts. View, filter (`all`, `succeeded`, `retrying`, `failed`), refresh, or clear history live on `/settings/webhooks/{id}` via the reactive OxWire `webhook-deliveries` component (re-checking `settings-manage` under the domain lock on every read and mutation).

## Watch digests

Users holding `receive-notifications` can keep BookStack's default immediate emails or switch to batched **Hourly** or **Daily** digests at `/my-account/notifications`:

- **Immediate (default):** Sends each watched page creation, update, comment, or mention through the standard `jobs` queue.
- **Hourly / Daily:** Records lightweight references `(recipient_user_id, initiator_user_id, kind, page_id, comment_id, cadence)` in `oxshelf_watch_digest_events` without copying page bodies or private excerpts into the queue table.

### Send-time permission re-verification and crash recovery

When a digest flush runs:

1. OxShelf paginates across all pending recipients via keyset pagination (preventing lower-ID failures from starving higher-ID users).
2. Under the domain lock, every queued item is re-verified live against the recipient's **current** account status, `receive-notifications` permission, book/chapter/parent-page visibility, watch ignore rules (`level = 0`), active watch/preference subscriptions, and comment existence. Revoked or deleted items are dropped silently without appearing in the email.
3. Duplicate updates for the same `(kind, page_id, comment_id)` are deduplicated into one clean digest entry before building the email.
4. OxShelf stamps a microsecond-aligned recoverable `claimed_at` lease (5-minute timeout), commits and releases all DB locks **before** contacting SMTP, and fences both completion (`sent_at`) and failure release (`claimed_at = NULL`) on that exact `claim_ts` so an expired worker resuming late can never clobber a newer worker's claim.
5. Sent digest rows older than 30 days are pruned automatically.

### Running digest flushes on a schedule

Invoke `oxshelf notifications:send-digests` from systemd timers or cron:

```sh
# Hourly watch digests (machine-readable JSON summary)
oxshelf notifications:send-digests --cadence=hourly --json

# Daily watch digests
oxshelf notifications:send-digests --cadence=daily --json
```

See the [systemd timer cookbook recipe](cookbook.md#8-schedule-hourly-and-daily-watch-digests-with-systemd-timers) for drop-in `.service` and `.timer` units.

## Next

- [MCP and REST API](mcp-and-api.md) — OpenAPI 3.1 (`/api/openapi.json`), Scalar (`/api/reference`), and OAuth 2.1 MCP.
- [CLI and operations](cli-and-operations.md) — `notifications:send-digests` and production daemon operations.
- [Security](security.md) — SSRF pinning, redirect policy, and `APP_KEY` encryption boundaries.
