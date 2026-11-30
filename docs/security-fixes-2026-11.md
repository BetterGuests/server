# Security fixes, November 2026 (ENG-779)

Author: Konner Harris. Date: 29 November 2026.

These changes come from the server security assessment for ENG-779. The full
assessment report (findings, test method, evidence) is kept private and shared
with the team directly. This file explains **what changed in the code and why**.
It deliberately leaves out step-by-step reproduction, because this repository
is public.

Each fix is its own pull request, based on `main`, so any one can be merged or
reverted without touching the others. None depends on another.

## Summary

| ID | Change | PR | Status |
|---|---|---|---|
| F-5 | Upgrade libraries with known advisories | #4 | Ready |
| F-2 | Check each uploaded file's real contents, not just its declared type | #5 | Ready |
| F-3 | Sign the approved file size into upload links | #6 | Ready |
| F-3 | Delete chore photos that fail their checks | #7 | Ready |
| F-3 | Per-account limits on the banner and chore photo upload-link routes | #8 | Ready |
| F-1 | Count only host-approved chores toward cash-back | #9 | **Needs a product decision (see below)** |
| F-7 | Limit test shortcuts to listed testers (`TEST_SKIP_ACCOUNTS`) | #3 | Ready; set `TEST_SKIP_ACCOUNTS` before merging |
| F-6 | Correct `SECURITY.md`; this file; `docs/security-testing.md` | this PR | Docs only |

## F-2: check uploaded files by their contents (#5)

`S3ObjectStore.Stat` (`internal/cashback/storage.go`) reads the first 16 bytes
of the stored object and compares them with the declared `Content-Type`
(`internal/cashback/sniff.go`, `contentMatches`). It recognises JPEG, PNG,
WebP, HEIC/HEIF and PDF. If the bytes don't match, `Stat` reports
`application/octet-stream`.

**Why.** The server used to trust the declared type, so any file could be
stored as long as it was *labelled* as an image or PDF. Every upload path
already calls `Stat` and checks the type against its own allow-list, so doing
the check in `Stat` covers all of them with no interface changes.

**Tests.** `internal/cashback/sniff_test.go` (12 cases).

## F-3: upload size, cleanup and limits (#6, #7, #8)

- **#6:** `PresignUpload` takes the approved `sizeBytes` and signs
  `Content-Length` into the presigned PUT link with `Content-Type`. The four
  object-store interfaces (`cashback`, `listings`, `profiles`, `proofs`), their
  `wiring.go` adapters and the test fakes pass the size through. The website
  already sends the exact declared size, so uploads are unchanged.
- **#7:** `CashbackService.discard` deletes a chore photo or chore example
  photo that fails its checks, as the listing, banner and proof paths already
  did.
- **#8:** the banner upload-link route and the chore photo upload-link route
  use `perAccountFunc(photoUploadBudget, …)`.

**Why.** The signed link didn't bind the declared size, two upload-link routes
had no route-specific limit, and rejected chore photos were never deleted.
Together, one account could fill the bucket and drive up storage cost.

## F-5: library upgrades (#4)

`golang.org/x/net` v0.60.0 → v0.62.0, `golang.org/x/crypto` v0.57.0 → v0.59.0,
`github.com/klauspost/compress` v1.19.2 → v1.20.2 (and `x/sys`, `x/text`,
`x/sync`). `govulncheck ./...` reports no vulnerabilities afterwards.

## F-6: `SECURITY.md` (this PR)

The checklist marked payment idempotency keys and webhook signature checks as
not done. Both are implemented, so the checklist now marks them done and says
how. A note on the upload checks was added; it describes #5 and #6, so read it
together with those PRs.

## F-1: settle cash-back only for approved chores (#9, needs a decision)

Migration `00079_settle_only_approved_chores.sql` redefines
`app.bookings_due_for_settlement` so a chore counts only when its submission is
`approved`. Before, `checking` (submitted, never reviewed) also counted. The
Down section restores the previous function exactly.

**Why it needs a decision.** The original settlement test expected unreviewed
chores to count, so "auto-accept if the host doesn't review in time" looks
deliberate. Merge #9 to require approval, or close it to keep auto-accept
(#5 still makes sure the photos are real images).

## Rolling back

| PR | How |
|---|---|
| #4, #5, #6, #7, #8 | Revert the merge commit. No data or schema changes. |
| #9 | `goose down` one step (restores the old function), then revert. |
| #3 | Revert, or set `TEST_SKIP_ACCOUNTS=all` to get the old behaviour back without reverting. |

## How this was tested

- Each branch: `go vet ./...` clean, and the unit tests of the packages it
  touches pass.
- #9: a local PostgreSQL 17 test database migrated to 79; the settlement
  integration test passes. `TestADisputeAlertsTheTeamOnceAndNeverGoesBackwards`
  fails locally on unchanged `main` as well, so it isn't caused by these PRs.
- `TestBackupAndRestoreRoundTrip` can't run on Windows (it executes
  `scripts/backup.sh`).

## Not changed here

Two items from the assessment depend on how the platform is deployed rather
than on this code. They're tracked in the private report and should be checked
on a staging environment.
