# Native ID check: testing

All test documents are synthetic: plain gradient images generated in the test,
and the public ICAO 9303 specimen MRZ ("Utopia", ERIKSSON ANNA MARIA). Never use
a real ID in tests, staging or screenshots.

## Running

```bash
go run ./cmd/dev test                                  # starts a local test DB and runs everything
go test ./internal/identity/ ./internal/identityproxy/  # identity packages only
```

Database tests skip unless `TEST_DATABASE_URL` and `TEST_SUPERUSER_DATABASE_URL`
are set (`cmd/dev test` sets them).

## What's covered

| Requirement | Test |
|---|---|
| Session creation, consent and policy version | `TestNativeIdentityCheckAgainstPostgres` / "consent and the current policy version are required" |
| Token stored only as a hash | … / "the token is stored only as a hash" |
| QR token replay | … / "the phone redeems the token once" |
| Cross-account token redemption | … / "another account can't redeem the QR token" |
| Expired token, stale session expiry | `TestNativeIdentityExpiredHandoffAndStaleSessions` |
| Cross-account read, upload, cancel (IDOR) | … / "another account can't read, upload to or cancel the session" |
| Malicious uploads (HTML, wrong side, bombs, sizes) | … / "uploads are validated before storage", `TestRefusesHostileUploads` |
| Status manipulation in SQL | … / "the account can't mark itself verified in the database" |
| Concurrent / duplicate submission | … / "a double submit processes once and lands in manual review" |
| Automation never verifies | `TestOnlyAnAdminApprovalReachesVerified`, `TestAssessNeverApprovesAndExplainsWhatToCheck` |
| Fail closed on processing error | `TestProcessingFailureNeverApproves`, `TestNativeIdentitySelfReviewAndFailClosed` |
| Admin authorization, self-review | … / "only an admin who isn't the subject can decide", `TestNativeIdentitySelfReviewAndFailClosed` |
| Audited review and photo views | … / "reviewing is audited and approval writes a passing verification" |
| Approval passes existing checks; revoke clears | same, … / "revoking clears the passing verification" |
| Automatic document deletion | … / "the worker deletes finished photos", `TestWorkerMarksPhotosDeletedOnlyAfterTheBucketConfirms` |
| Deleted accounts lose their photos | `TestNativeIdentityDeletedAccountsLoseTheirPhotos` |
| Passport MRZ, check digits, expiry | `TestParsesTheICAOSpecimen`, `TestTamperedFieldsFailTheirChecks`, `TestPassportReaderUsesOnlyTheMRZBand` |
| License barcode assessment | `TestAssessNeverApprovesAndExplainsWhatToCheck` (barcode parsing itself: Jason's tests in `internal/verification`) |
| No document fields in signals | `TestAssessKeepsOnlyNonIdentifyingFacts` |
| Service isolation: unsigned, wrong secret, path swap | `TestServiceRefusesUnsignedOrReplayedRequests` |
| Account comes only from the signature | `TestServiceOverHTTPAgainstPostgres` |
| Main API config, redirects, service down | `TestConfigOnlyAcceptsPrivateOrTLSAddresses`, `TestFailsClosedWhenTheServiceIsDownOrRedirects` |
| Path traversal and bad IDs never forwarded | `TestRefusesBeforeForwarding`, `TestReviewRoutesForwardOnlyWellFormedIDs` |
| Native rows never sent to Persona/Stripe | `TestANativeCheckNeverReachesAProvider` |
| Schema: RLS on every table, FK indexes | `TestDatabaseSecurityBoundary`; `TestEveryForeignKeyHasAnIndex` (server PR #12) |

**Not covered yet:** camera permissions, desktop and mobile UI, accessibility
(web UI pending); real ZXingReader and tesseract runs (not installed on the
test machine; readers are tested with a stand-in command); staging end-to-end.

## Results (29 November 2026, Windows, Go 1.26.11, local PostgreSQL 17)

Reported as run; nothing omitted.

- `go build ./...`, `go vet ./...`: clean.
- `go test ./internal/identity/ ./internal/identityproxy/ ./internal/verification/`: **pass**.
- `go test -p 1 ./...`: everything passes except tests that also fail on
  unchanged `main` on this machine:
  - `TestBackupAndRestoreRoundTrip`: runs `scripts/backup.sh`, can't run on Windows.
  - `TestADisputeAlertsTheTeamOnceAndNeverGoesBackwards` and four
    `internal/cancellations` tests: count alerts sent to every admin, and the
    shared local test database holds leftover admin accounts from earlier runs.
  - `TestSettlementAgainstPostgres`: the local database has server PR #9's
    settlement function applied; passes with `main`'s.
- `-race`: not run (needs cgo, unavailable on this machine).
- `govulncheck ./...`: no vulnerabilities in code paths called. Four in
  required modules aren't called; server PR #4 upgrades them.
- `gosec` on `internal/identity`, `internal/identityproxy`, `cmd/identity`: 2 findings, both reviewed:
  - G705 `http.go` (photo response): the bytes are BetterGuest's own
    re-encoded JPEG, served `image/jpeg` with `nosniff`. Not exploitable.
  - G204 `reader.go` (subprocess): the program is the constant `tesseract`;
    arguments are a temp file path the code creates and fixed flags.

## Dependency review

No new Go modules. The service uses the Go standard library image decoders,
the existing `minio-go` client, and two packages already in the build image:
`zxing-cpp-tools` (Apache-2.0) and `tesseract-ocr` (Apache-2.0). Neither
includes face detection or matching. Keep them patched with the base image.
