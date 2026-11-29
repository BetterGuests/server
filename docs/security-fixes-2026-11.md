# Security fixes, November 2026 (ENG-779)

Branch: `konner/pentest-fixes`, based on `main` @ `6d060f9`.
Author: Konner Harris. Date: 28 November 2026.

These changes come from the server security assessment for ENG-779. The full
assessment report (findings, test method, evidence) is kept private and shared
with the team directly. This file explains **what changed in the code and why**.
It deliberately leaves out step-by-step reproduction, because this repository
is public.

## Summary

| ID | Change | Commit | Status |
|---|---|---|---|
| F-2 | Check each uploaded file's real contents, not just its declared type | `1419045` | Ready |
| F-3 | Lock the approved file size into upload links; delete rejected uploads; per-account limits on two upload routes | `1419045` | Ready |
| F-5 | Upgrade libraries with known advisories | `1419045` | Ready |
| F-6 | Correct `SECURITY.md` | `1419045` | Ready |
| F-1 | Count only host-approved chores toward cash-back | `4ef729a` | **Needs a product decision (see below)** |

## F-2: check uploaded files by their contents

**What changed.** `internal/cashback/storage.go` `S3ObjectStore.Stat` now reads
the first 16 bytes of the stored object and compares them with the file's
declared `Content-Type` (`internal/cashback/sniff.go`, `contentMatches`). It
recognises JPEG, PNG, WebP, HEIC/HEIF and PDF. If the bytes don't match the
declared type, `Stat` reports `application/octet-stream`.

**Why.** Before, the server trusted the `Content-Type` the uploader declared.
Banners, chore photos, chore example photos and property-proof documents never
had their bytes checked, so any file could be stored as long as it was
*labelled* as an image or PDF. That weakens the evidence behind cash-back and
property proofs.

**Why it's done in `Stat`.** Every upload path (listing photos, banners, chore
photos, chore examples, proofs) already calls `Stat` and then checks the
content type against its own allow-list. Reporting an unknown type from `Stat`
means every path rejects mismatched files, with no change to each service or
its interface. Paths that already deleted rejected files keep doing so.

**Tests.** `internal/cashback/sniff_test.go` (12 cases, including text and HTML
labelled as images).

## F-3: lock the upload size, clean up rejected files, limit upload links

**What changed.**
- `PresignUpload` now takes the approved `sizeBytes` and signs `Content-Length`
  into the presigned PUT link, alongside `Content-Type`. The four object-store
  interfaces (`cashback`, `listings`, `profiles`, `proofs`), their `wiring.go`
  adapters and the test fakes were updated to pass the size through.
- `CashbackService` deletes a chore photo or chore example photo that fails
  its checks (`discard`), the same way the listing, banner and proof paths
  already did.
- `routes.go`: the banner upload-link route and the chore photo upload-link
  route are now wrapped in `perAccountFunc(photoUploadBudget, …)`.

**Why.** The server checked the size the client *declared*, but the signed
link didn't bind it, so storage would accept a much larger file through the
same link. Combined with two upload-link routes having no route-specific limit
and rejected chore photos never being deleted, one account could fill the
bucket and drive up storage cost.

**Effect on clients.** The website already declares the exact size of the
bytes it uploads (`file.size` / the resized `Blob.size`), so uploads are
unchanged. A client that declares a size different from what it sends will now
get a storage error.

**Checked.** A presigned link from `minio-go` with these headers lists
`content-length;content-type;host` in `X-Amz-SignedHeaders`.

## F-5: library upgrades

`golang.org/x/net` v0.60.0 → v0.62.0, `golang.org/x/crypto` v0.57.0 → v0.59.0,
`github.com/klauspost/compress` v1.19.2 → v1.20.2 (and their `x/sys`, `x/text`,
`x/sync` dependencies). The older versions had published advisories. The API
didn't call the affected code, but upgrading removes the risk. `govulncheck
./...` now reports no vulnerabilities.

## F-6: `SECURITY.md`

The checklist marked payment idempotency keys and webhook signature checks as
not done, and described payments as stubs. Both are implemented, so the
checklist now marks them done and describes how. A note on the new upload
checks was added.

## F-1: settle cash-back only for approved chores (needs a decision)

**What changed.** Migration `00076_settle_only_approved_chores.sql` redefines
`app.bookings_due_for_settlement` so a chore counts toward cash-back only when
its submission is `approved`. Before, `checking` (submitted, never reviewed)
also counted. `internal/settlements/store_integration_test.go` now approves one
chore, leaves one unreviewed and expects only the approved one to count. The
migration's Down section restores the previous function exactly.

**Why.** With the old rule, if a host didn't review before settlement, a guest
was refunded for any submitted chore photo, whatever it showed. Together with
F-2, that meant unreviewed, unrelated uploads could earn cash-back.

**Why it needs a decision.** The original settlement test inserted unreviewed
chores and expected them to count, so "auto-accept if the host doesn't review
in time" looks like a deliberate rule. Keep one of these:
- **Require approval:** merge as is.
- **Keep auto-accept:** drop commit `4ef729a` (`git revert 4ef729a`, or leave
  it out when merging). F-2 still makes sure the photos are real images. Hosts
  could also be reminded before the review window closes.

Nothing else on this branch depends on `4ef729a`.

## Related

- `docs/security-testing.md`: how to re-run these checks after future changes.
- Test-shortcut allow-list (`TEST_SKIP_ACCOUNTS`): separate pull request, documented in `docs/test-shortcuts.md` on that branch.

## How this was tested

- `go build ./...` and `go vet ./...`: clean.
- Full `go test -p 1 ./...` against a local PostgreSQL 17 test database with
  all migrations (through 00076): 43 packages pass. `TestBackupAndRestoreRoundTrip` can't run
  on Windows (it executes `scripts/backup.sh`) and fails the same way on
  unchanged `main`.
- `govulncheck ./...`: no vulnerabilities.
- Migration 00076 was applied to a local database with sample data: an
  unreviewed chore no longer counts, and an approved one does.

## Deploying

1. Run migrations before starting the new API (`00076`, only if F-1 is kept).
2. No new environment variables.
3. The storage bucket must honour signed `Content-Length` on presigned PUTs (S3
   and S3-compatible stores do).

## Not changed here

Two items from the assessment depend on how the platform is deployed rather
than on this code. They're tracked in the private report and should be checked
on a staging environment.
