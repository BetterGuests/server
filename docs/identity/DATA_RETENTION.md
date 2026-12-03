# Native ID check: data retention

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Data retention policy (draft) |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. Periods are engineering defaults, not approved retention periods. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Deletion behaviour is tested (worker, account deletion, legal holds). |
> | Not verified | Retention periods (counsel, question 7); backup retention; bucket lifecycle rule not yet created. |
> | Last updated | 29 November 2026 |

**Draft for legal review.** Periods marked "proposed" need counsel's sign-off
(`LEGAL_REVIEW_CHECKLIST.md`). Illinois 625 ILCS 5/6-117.1(a) says driver's
license information "may not be maintained or stored for longer than what is
strictly necessary"; that's the standard applied here.

## What is kept, why, and for how long

| Data | Where | Purpose | Who can read | Retention |
|---|---|---|---|---|
| Document photos (re-encoded JPEG, no EXIF) | private bucket `identity/<session>/<doc>.jpg` | a reviewer's decision | the account owner's session (metadata only); admins while in review (audited) | deleted within seconds of approval, rejection, cancel, withdrawal or expiry (the worker is woken at each; its 5-minute timer retries failures). Unreviewed: closed after `IDENTITY_REVIEW_LIMIT_DAYS` (default **7**; max 90), then deleted. Bucket lifecycle backstop: 30 days |
| Photo metadata (side, size, dimensions, quality numbers) | `app.identity_documents` | show capture problems; prove deletion | owner, admins | kept with the session, `deleted_at` set when the photo is removed |
| Session (state, document type, assurance, review reasons, yes/no signals, **passport only:** issuing country and expiry **month** (nothing from license barcodes, see REGULATORY_MATRIX), policy version, consent time, decision, reviewer) | `app.identity_sessions` | the outcome, appeals, audit | owner, admins | **proposed:** life of the account, deleted with it (FK cascade on account deletion) |
| Selfie photo (flag on only; re-encoded JPEG, no EXIF) | private bucket, same key pattern, side `selfie` | a reviewer's decision and the comparison | admins while in review (audited) | the same rules as document photos above |
| Face comparison status, score (3 decimals), several-faces flag (flag on only) | `app.identity_sessions` | a hint for the reviewer | admins through the API; the shared database role can read it | erased by the worker at the first cleanup after the decision (migration 00098); kept under a legal hold |
| Handoff token **hash** | `app.identity_handoffs` | single-use QR | owner | **proposed:** with the session; useless after 10 minutes |
| Audit events (who did what, no document data) | `app.identity_audit_events` | security and appeals | admins | **default:** 1 year (`IDENTITY_AUDIT_RETENTION_DAYS`, 365–3650), deleted by the worker; kept while the session is under a legal hold |
| Verification outcome | `app.identity_verifications` (`native_<session>`) | existing "passed" checks across the product | owner, existing admin tools | follows the existing verification retention (redaction worker) |

**Not stored anywhere:** name, document number, birth date, address, MRZ or
barcode text, face crops, face landmarks, face templates. They exist only in memory while one submission is
assessed, plus a temporary file the barcode and MRZ readers write (mode 0600)
and delete when they finish.

## Places data could persist

| Place | Status |
|---|---|
| Database replicas and backups | Session metadata only (no fields, no photos). Backups follow the existing schedule; deletion takes effect as backups age out. **Counsel:** confirm backup retention is acceptable |
| Bucket versions | Versioning must be off or expire noncurrent versions in 1 day (`RAILWAY_DEPLOYMENT.md`) |
| Temporary files | `os.MkdirTemp` per read, removed with `defer`; on a crash, the container's disk is discarded on restart |
| Logs | Errors are logged by type only; no document fields, no tokens |
| Sentry / PostHog | The service has no Sentry or analytics. The website must keep both off the ID check pages (web UI work) |
| Browser storage | The website must not put photos or tokens in local or session storage (web UI work) |
| URLs | The handoff token is in the URL fragment, never sent to a server |
| Caches and queues | None; processing is synchronous inside the submit request |

## Deletion on request

- **Cancel** (person): the photos are deleted on the next worker run.
- **Account deletion**: deletion is soft (an `account_deletions` row), so the
  worker closes every open session of a deleted account (open ones cancelled,
  submitted ones rejected with `account_deleted`) and deletes their photos on
  its next run (`TestNativeIdentityDeletedAccountsLoseTheirPhotos`). Session
  metadata then follows the account-deletion policy. **Counsel:** confirm
  whether it should be erased as well.
- **Legal hold**: an admin can place a hold with a reason
  (`POST /api/v1/admin/identity/reviews/{id}/hold`). Held sessions' photos and
  audit events aren't deleted until the hold is released; placing and releasing
  are audited (`TestNativeIdentityLegalHoldsAndAuditRetention`).

Selfies and scores follow these lines: cancel, expiry, review limit and account
deletion delete the selfie with the other photos; a legal hold keeps both. The
score of a deleted account is erased on the same worker run once its sessions
are closed (`TestNativeIdentitySelfieFollowsHoldsAndAccountDeletion`,
`TestNativeIdentityFaceScoresExpireAfterThreeYears`). Backups keep erased
scores until they age out.
