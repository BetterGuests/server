# Native ID check: API reference

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Engineering reference |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Every route is exercised by tests in `internal/identity` and `internal/identityproxy`. |
> | Not verified | Not checked against a deployed service. |
> | Last updated | 29 November 2026 |

Two layers:

- **Public routes** on the main API (`/api/v1/identity/*`, `/api/v1/admin/identity/*`).
  Clerk-authenticated, rate-limited, forwarded by `internal/identityproxy`.
  Mounted only when `IDENTITY_SERVICE_URL` and `IDENTITY_SERVICE_SECRET` are set.
- **Service routes** on the private identity-verification service (`/internal/v1/*`).
  Callable only with a valid HMAC signature (`internal/identity/servicesig.go`).

Every response is `Cache-Control: no-store`. Errors are `{"error": "<sentence>"}`.
No response contains a name, document number or birth date: none are stored.

## Session object

```json
{
  "id": "uuid",
  "state": "awaiting_document | document_received | processing | manual_review | verified | rejected | expired | cancelled | revoked",
  "document_type": "drivers_license | state_id | passport",
  "expires_at": "RFC 3339",
  "submitted_at": "RFC 3339",
  "assurance": "none | document_received | document_readable | format_validated",
  "review_reasons": ["barcode_unreadable", "mrz_unreadable", "mrz_check_failed", "document_expired", "fields_inconsistent", "quality_low", "processing_error", "unsupported_document"],
  "decision_reason": "document_reviewed | unreadable | expired | mismatch | suspected_tampering | unsupported_document | review_window_closed | revoked_by_team",
  "decided_at": "RFC 3339",
  "sides_uploaded": ["front", "back"],
  "phone_connected": true,
  "documents_deleted": false,
  "created_at": "RFC 3339",
  "issuing_country": "USA",
  "issuing_region": "IL",
  "document_expires_month": "2029-05-01T00:00:00Z"
}
```

Optional fields are omitted when empty. `verified` is reached only by an admin
approval (see `VERIFICATION_ASSURANCE.md`).

## Person routes

| Method and path | Body | Success | Errors |
|---|---|---|---|
| `POST /api/v1/identity/sessions` | `{"consent": true, "policy_version": "native-id-2026-11-29"}` | 201 `{"session", "handoff_token", "handoff_expires_at"}` | 422 consent missing or outdated policy; 409 a check is in review. A verified account may start again to update its ID; the earlier approval keeps counting until the new check is decided, and revoking a check revokes every approval on the account |
| `POST /api/v1/identity/sessions/claim` | `{"token": "<from the QR fragment>"}` | 200 session | 410 expired, used, or another account's token |
| `GET /api/v1/identity/sessions/{id}/status` | | 200 session | 404 not yours or unknown |
| `POST /api/v1/identity/sessions/{id}/upload?side=front\|back\|passport&document_type=…` | raw JPEG or PNG, ≤ 12 MB | 200 `{"session", "quality"}` | 422 wrong side, unsupported or unreadable image, wrong dimensions; 413 too large; 409 document type changed or session not open |
| `POST /api/v1/identity/sessions/{id}/submit` | | 200 session (`manual_review`) | 422 sides missing; 409 not open |
| `POST /api/v1/identity/sessions/{id}/cancel` | | 200 session (`cancelled`) | 409 already submitted |
| `GET /api/v1/identity/status` | | 200 latest session, or `{"state": "not_started"}` | |

Starting a session cancels any unsubmitted session on the account, so starting
again on another device replaces it. Submit is idempotent: a second call while
processing or in review returns the session unchanged.

`quality` is `{Width, Height, Sharpness, GlareFraction, MeanLuma, Problems}`;
`Problems` may contain `blurry`, `glare`, `too_dark`. They're capture hints.

### Handoff (desktop to phone)

1. Desktop calls `POST /sessions` and gets `handoff_token`.
2. Desktop shows a QR code for `https://<site>/verify/continue#t=<handoff_token>`.
   The token is in the URL **fragment**, so it never reaches servers, proxies or
   analytics. It's 32 random bytes, valid 10 minutes, single use, and stored only
   as a SHA-256 hash.
3. The phone signs in **as the same account** and calls `POST /sessions/claim`.
   Another account's token, a replay, or an expired token gets 410 and is audited.
4. Desktop polls `GET /sessions/{id}/status`; `phone_connected` turns true.

Accessible alternative: the same page can show the link to copy, and the person
can continue on any device signed in to the same account.

## Admin routes

| Method and path | Body | Success | Errors |
|---|---|---|---|
| `GET /api/v1/admin/identity/reviews` | | 200 `{"reviews": [session…]}` (oldest first, max 100) | 403 not an admin |
| `GET /api/v1/admin/identity/reviews/{id}` | | 200 `{"session", "documents": [{id, side, size_bytes, width, height, quality, created_at, deleted}]}` | 403 not an admin or own check |
| `GET /api/v1/admin/identity/reviews/{id}/documents/{document_id}` | | 200 `image/jpeg`, inline | 403; 409 not in review or photos deleted |
| `POST /api/v1/admin/identity/reviews/{id}/hold` | `{"hold": true, "reason": "…"}` or `{"hold": false}` | 200 `{"held": bool}` | 403 not an admin; 422 hold without a reason |
| `POST /api/v1/admin/identity/reviews/{id}/decision` | `{"action": "approve\|reject\|revoke", "reason": "<decision_reason>"}` | 200 session | 403; 422 reason doesn't fit the action; 409 not decidable now |

`approve` needs `document_reviewed`. `reject` needs `unreadable`, `expired`,
`mismatch`, `suspected_tampering` or `unsupported_document`. `revoke` (on a
verified check) needs `revoked_by_team` or a rejection reason. Opening a review
and viewing each photo are audited with the reviewer's account.

## Service routes (private)

| Public route | Service route |
|---|---|
| `POST /identity/sessions` | `POST /internal/v1/sessions` |
| `POST /identity/sessions/claim` | `POST /internal/v1/sessions/claim` |
| `GET /identity/sessions/{id}/status` | `GET /internal/v1/sessions/{id}` |
| `POST /identity/sessions/{id}/upload` | `PUT /internal/v1/sessions/{id}/documents/{side}?document_type=` |
| `POST /identity/sessions/{id}/submit` | `POST /internal/v1/sessions/{id}/submit` |
| `POST /identity/sessions/{id}/cancel` | `POST /internal/v1/sessions/{id}/cancel` |
| `GET /identity/status` | `GET /internal/v1/status` |
| `GET /admin/identity/reviews[/{id}[/documents/{doc}]]` | `GET /internal/v1/reviews[/{id}[/documents/{doc}]]` |
| `POST /admin/identity/reviews/{id}/decision` | `POST /internal/v1/reviews/{id}/decision` |

Also `GET /health` (process up) and `GET /ready` (database reachable), unsigned,
with empty bodies.

Signature headers: `X-Identity-Timestamp`, `X-Identity-Account`,
`X-Identity-Nonce`, `X-Identity-Signature` = hex HMAC-SHA256 over method, path,
timestamp, account, nonce and SHA-256 of the body. Accepted within ±2 minutes;
each nonce once per process.

## Rate limits (per account, main API)

| Route | Limit |
|---|---|
| start, submit, cancel | 10 per hour |
| claim | 10 per 15 minutes |
| upload | 60 per hour |
| admin review routes | 600 per hour |
| status reads | none (the desktop polls) |

## Selfie comparison (`IDENTITY_FACE_MATCH` on)

### Requirements

| Method and path | Success | Errors |
|---|---|---|
| `GET /api/v1/identity/requirements?state=CA` (service: `GET /internal/v1/requirements`) | 200 `{"policy_version": "native-id-2026-11-29"}` with the flag off. With it on, `"ask_state": true`, plus `"selfie_policy_version": "native-id-face-2026-11-30"` when `state` is not in `IDENTITY_FACE_MATCH_BLOCKED_STATES` and is not MD or OR | 401 signed out; 503 service unreachable |

The route exists with the flag off. It isn't rate-limited per account.

### Changes to person routes

- `POST /sessions` takes `state` with the consent and accepts either version
  `requirements` offers for it, so the selfie is always optional. Any other
  gets 422 `the ID check terms changed; review them again`.
- The session object gains `"selfie_required": true` when the flag is on and
  the session recorded the biometric version. The field is absent otherwise.
- `assurance` may be `selfie_compared`.
- `sides_uploaded` may contain `selfie`.
- `POST /sessions/{id}/upload?side=selfie&document_type=<the session's type>`
  takes the same raw JPEG or PNG with the same limits (including a shortest
  side of at least 600 pixels). Send it upright.

| Selfie upload or submit | Response |
|---|---|
| Flag off | 422 `choose a document type and side` |
| Session began without the biometric version | 422 `agree to the selfie comparison terms before adding a selfie` |
| Submit without a selfie when `selfie_required` | 422 `add your selfie before sending` |

A session that began before the flag was turned on has no `selfie_required` and
finishes without a selfie. Turning the flag off lets open sessions finish
without one.

No person route returns a score, a comparison status or a face count.

### Changes to admin review

`GET /api/v1/admin/identity/reviews/{id}`: `documents` may include one with
`"side": "selfie"`, viewed through the same audited document route, and the item
may include:

```json
"face_match": {
  "status": "compared",
  "score": 0.514,
  "suggested_threshold": 0.363,
  "several_faces_in_selfie": false
}
```

| Field | Meaning |
|---|---|
| `status` | `compared`, `no_face_on_document`, `no_face_in_selfie`, `unavailable` |
| `score` | cosine similarity, -1 to 1, higher is more alike; present only with `compared` |
| `suggested_threshold` | OpenCV's published value for ordinary photo pairs; **unmeasured** for selfie against a printed ID photo |
| `several_faces_in_selfie` | more than one face was found; the largest was compared |

`face_match` is absent when no comparison was recorded (flag off, older
consent, a rescued stuck session, or the score already erased). The review
queue list doesn't include it. Decision actions and reasons are unchanged.
