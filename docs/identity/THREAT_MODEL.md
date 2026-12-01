# Native ID check: threat model

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Security analysis |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Each control names its test; those tests pass locally. |
> | Not verified | No independent security test of this feature; not tested on staging. |
> | Last updated | 29 November 2026 |

Scope: the browser flows, `internal/identityproxy` on the main API, the
identity-verification service, its database tables and the document bucket.
Method: STRIDE per boundary. "Test" names the automated check; "—" means none.

## Assets

1. Document photos (government ID images) in the private bucket.
2. Session state, especially `verified`.
3. Handoff tokens (desktop to phone).
4. `IDENTITY_SERVICE_SECRET` and the bucket credentials.
5. The audit trail.

## Boundaries and threats

| # | Threat | Control | Test |
|---|---|---|---|
| T1 | Someone calls the identity service directly | No public domain; every request needs an HMAC signature over method, path, account, nonce and body hash | `TestServiceRefusesUnsignedOrReplayedRequests` |
| T2 | A captured service request is replayed | ±2 min window; each nonce recorded once in the database (`identity_request_nonces`), so it holds across replicas; path and body are signed | `TestReplayIsRefusedAcrossReplicas` |
| T3 | The main API is tricked into signing for another account | The account comes from Clerk's verified session; the service ignores any account in the body (unknown fields refused) | `TestServiceOverHTTPAgainstPostgres` |
| T4 | A signed request is redirected or sent to a lookalike host | Service URL must be `*.railway.internal`, localhost or https; redirects aren't followed | `TestConfigOnlyAcceptsPrivateOrTLSAddresses`, `TestFailsClosedWhenTheServiceIsDownOrRedirects` |
| T5 | QR token stolen (shoulder surfing, screenshot) | 10 min, single use, **bound to the account**: the thief must also be signed in as the victim | `TestNativeIdentityCheckAgainstPostgres` ("another account can't redeem") |
| T6 | Token guessed | 256-bit random, hashed lookup, 10 claims per 15 min per account | — (rate limit is the existing middleware) |
| T7 | Token leaks through logs or analytics | Token lives in the URL fragment; the claim sends it in a JSON body | web UI review |
| T8 | IDOR: read, upload to or cancel another account's session | RLS on every table; the store also checks the owner | `TestNativeIdentityCheckAgainstPostgres` |
| T9 | A person marks themselves verified (API bug, SQL injection) | RLS update rule can't write `verified`, `revoked`, decisions or the verification link; column-level grants | "the account can't mark itself verified in the database" |
| T10 | An admin approves their own check | Policy and store refuse `account_id = reviewer` | `TestNativeIdentitySelfReviewAndFailClosed` |
| T11 | Malicious image (polyglot, decompression bomb, huge dimensions, EXIF payload) | Size cap before reading, signature check, header dimensions before decode, full re-encode to JPEG | `TestRefusesHostileUploads`, "uploads are validated before storage" |
| T12 | Image or barcode decoder exploit | Decoders run only in the isolated service, with no listing or payment credentials | — |
| T13 | Document data leaks through logs or Sentry | Errors are logged by type only; tool stderr isn't logged; no fields stored | code review |
| T14 | Processing failure approves someone, or a crash strands a session | Every failure ends in manual review (`ActionProcessError`); checks are capped at 20 s, inside the API's 30 s response limit; the worker moves sessions stuck in processing for 15 min to manual review | `TestProcessingFailureNeverApproves`, `TestNativeIdentityStuckProcessingGoesToAPerson` |
| T15 | Service down treated as success | Proxy answers 503 "nothing was approved" | `TestFailsClosedWhenTheServiceIsDownOrRedirects` |
| T16 | Double submit or race creates two runs or two sessions | Row lock on submit; one open session per account (unique index) | "a double submit processes once" |
| T17 | Photos kept longer than needed | Worker deletes on decision, expiry or cancel; reviews close after the limit; marked deleted only after the bucket confirms | `TestWorkerMarksPhotosDeletedOnlyAfterTheBucketConfirms`, "the worker deletes finished photos" |
| T18 | Reviewer bulk-downloads documents | One photo per request, inline, audited; only while in review; no export route | "reviewing is audited" |
| T19 | Hosts see a guest's documents | No host route exists; RLS allows only the owner and admins | — |
| T20 | Biometric processing runs unnoticed | Off unless `IDENTITY_FACE_MATCH` is true; separate consent version; face code only in the identity service | `TestSelfieUploadWithTheFlagOffAnswersAsBefore`, `TestTheMainAPINeverLinksFaceComparison` |
| T23 | Swapped or tampered model file | SHA-256 checked at build and at load | `TestRefusesAModelThatDoesNotMatchItsChecksum` |
| T24 | A selfie taken without biometric consent | Service, store and row-level security refuse it | `TestNativeIdentitySelfieNeedsTheBiometricConsent` |
| T25 | A comparison failure approves or strands a check | No score recorded; a person decides | `TestAComparisonThatFailsLeavesNoScore`, `TestNativeIdentityFaceFailureKeepsTheDocumentResult` |
| T26 | Photo, screen or generated face passed as a selfie | **None** (no liveness); the reviewer judges | none |
| T21 | Test shortcut grants verification in production | The native check has no shortcut; existing ones are limited by `TEST_SKIP_ACCOUNTS` (server PR #3) | PR #3 tests |
| T22 | Bucket credentials reused for listing photos | Service refuses to start if `IDENTITY_S3_BUCKET` equals `S3_BUCKET` | — |

## Known residual risks

- **Self-written assessment fields.** Because the service and the main API
  share the `betterguests_app` role, a main-API bug could overwrite a pending
  session's `assurance` or `review_reasons`. It can't reach `verified` (a
  reviewer still decides on the photos). A dedicated service role closes this.

- **Ownership isn't established**, with or without selfie comparison (see `VERIFICATION_ASSURANCE.md`).
- **Shared database role.** The service uses the same `betterguests_app` role
  as the main API. RLS keeps accounts apart, but a main-API compromise could
  read identity metadata (not photos). A dedicated role is a follow-up that
  needs Railway database admin access.
- **Tesseract and ZXing** are native code fed with untrusted images. Keep the
  image's apt packages patched and the service isolated.
- **Pre-existing:** the app role can update its own `identity_verifications.status`
  (`identity_verifications_update`), which the Persona webhook relies on. Not
  changed here, so reported to Jason separately.
