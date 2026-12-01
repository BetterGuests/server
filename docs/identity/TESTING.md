# Native ID check: testing

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Test plan and recorded results |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Results are copied from real local runs on 29 Nov 2026 (Windows, Go 1.26.11, PostgreSQL 17). |
> | Not verified | Real ZXingReader and tesseract, real browsers and cameras, CI, staging. |
> | Last updated | 29 November 2026 |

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
| Nothing kept from license barcodes (CA 1798.90.1, TX 521.126) | `TestAssessKeepsNothingFromALicenseBarcode` |
| Replay refused across replicas | `TestReplayIsRefusedAcrossReplicas` |
| Legal holds and audit retention | `TestNativeIdentityLegalHoldsAndAuditRetention` |
| Stuck processing goes to a person | `TestNativeIdentityStuckProcessingGoesToAPerson` |
| **Real readers** on synthetic documents (ZXing PDF417, Tesseract MRZ) | `TestRealReadersOnSyntheticDocuments` (needs `IDENTITY_REAL_TOOLS=1`) |
| MRZ repair of real Tesseract misreads; repair can't fake a pass | `TestRepairRecoversRealTesseractMisreads`, `TestRepairCanNotManufactureAPass` |
| Passport MRZ, check digits, expiry | `TestParsesTheICAOSpecimen`, `TestTamperedFieldsFailTheirChecks`, `TestPassportReaderUsesOnlyTheMRZBand` |
| License barcode assessment | `TestAssessNeverApprovesAndExplainsWhatToCheck` (barcode parsing itself: Jason's tests in `internal/verification`) |
| No document fields in signals | `TestAssessKeepsOnlyNonIdentifyingFacts` |
| Service isolation: unsigned, wrong secret, path swap | `TestServiceRefusesUnsignedOrReplayedRequests` |
| Account comes only from the signature | `TestServiceOverHTTPAgainstPostgres` |
| Main API config, redirects, service down | `TestConfigOnlyAcceptsPrivateOrTLSAddresses`, `TestFailsClosedWhenTheServiceIsDownOrRedirects` |
| Path traversal and bad IDs never forwarded | `TestRefusesBeforeForwarding`, `TestReviewRoutesForwardOnlyWellFormedIDs` |
| Schema: RLS on every table, FK indexes | `TestDatabaseSecurityBoundary`; `TestEveryForeignKeyHasAnIndex` (server PR #12) |

**Real readers (29 Nov 2026).** `TestRealReadersOnSyntheticDocuments` passed with
real engines on synthetic photos (testdata/generate.py: fake data, no faces,
slight tilt and blur, sent through the upload intake first):
- PDF417: the zxing-cpp 3.2.0 library (via its official Python package and a
  shim taking ZXingReader's arguments; the CLI isn't packaged for the test
  machine). Railway uses the `zxing-cpp-tools` CLI, so run this test once on
  the Railway image too.
- MRZ: Tesseract 4.1.1 (Ubuntu 22.04 package, run in WSL). Raw Tesseract
  output misread the '<' filler and O/0; the reader now upscales the band and
  repairs characters by MRZ position, and check digits confirm the repair.
  Before this fix, real passports would have come back unreadable.
- Each read took 1–3 s.

**CI with the real Railway packages (29 Nov 2026, PR #30).** GitHub Actions
installed `zxing-cpp-tools` 2.3.0 (the real `ZXingReader` CLI) and
Tesseract 5.5.0 on Ubuntu 24.04 and ran `TestRealReadersOnSyntheticDocuments`
and the repair tests: all passed. The same run's `test` job applied every
migration through 00087 and passed the full suite (unit and integration) on
Linux. CI now runs on every pull request, including stacked ones.

**Pages in a browser and automated accessibility (29 Nov 2026).** The real web
components (web PR #7) were mounted through a temporary local preview, since
signed-in pages need Clerk keys this machine doesn't have. They were
screenshotted at 390 px and 1280 px in Edge (reduced motion on) and checked
with axe-core against WCAG 2.0/2.1/2.2 A and AA rules:
- `/verify/id` disclosure: **0 violations** (phone and desktop).
- Capture flow and every result state (in review, verified, rejected,
  expired): one finding each, a missing `<title>` that came from the preview
  wrapper, not the product (the real pages set one).
- Seen as intended: disclosure before anything else; Continue disabled until
  consent; license, state ID and passport as equal choices; alignment frame;
  "Choose a photo instead" alternative.

Automated checks find only part of accessibility problems. A manual pass with
VoiceOver (iOS) and TalkBack (Android) is still needed.

**Not covered yet:** camera permissions on real phones, a manual
screen-reader pass, staging end-to-end, real (non-synthetic) document variety:
fonts, lighting, laminate glare, worn barcodes.

## Results (29 November 2026, Windows, Go 1.26.11, local PostgreSQL 17)

Latest run: on top of the whole stack (through PR #27), after the second review pass.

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

## Selfie comparison (29 November 2026, macOS arm64, Go 1.26.5, PostgreSQL 17.12)

All pictures are drawn by `internal/facematch/testdata/reference.py` or
generated in the tests: no photographs of people or IDs.

```bash
go run ./cmd/facemodels
go run ./cmd/dev test
FACEMATCH_REQUIRE_MODELS=1 go test -count=1 -v ./internal/facematch/
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -tags facemodels -o /dev/null ./cmd/identity
```

Without the models, tests that need them skip unless
`FACEMATCH_REQUIRE_MODELS=1`. CI's `test` job doesn't fetch them; the
`face-models` job does, but runs without a database, so the end-to-end test
skips there.

| What | Test |
|---|---|
| Detector boxes, landmarks and scores match OpenCV 5.1.0 (within 0.5 px and 0.002) | `TestDetectorMatchesOpenCVOnDrawnFaces` |
| Recognizer templates match OpenCV (within 0.001 per value) on the same aligned picture | `TestRecognizerMatchesOpenCVOnTheSameAlignedPicture` |
| Whole comparison within 0.01 of OpenCV | `TestWholeComparisonStaysCloseToOpenCV` |
| Checksums, startup refusal, errors, crashes, timeouts, no face, several faces, sideways | `internal/facematch` |
| Real matcher through the service and database | `TestARealComparisonReachesTheReviewerThroughTheService` |
| Consent version, flag off behaviour, holds, deletion, erasure, no automatic decision | `internal/identity/face*_test.go` |
| Face code never linked into the main API | `TestTheMainAPINeverLinksFaceComparison` |

Results: the full suite passed against a throwaway local PostgreSQL with every
migration through 00090, using the same roles and variables as
`go run ./cmd/dev test` (Docker wasn't available, so that command itself wasn't
run). `-race` passed for `internal/identity`, `internal/identityproxy`,
`internal/facematch` and `cmd/identity`. 00090's down and up steps were applied
by hand with selfie rows present. The Linux amd64 build succeeded; it was not run
on Linux. `TestRealReadersOnSyntheticDocuments` with Tesseract 5.5.5 failed its
passport MRZ case (composite check digit) identically on unchanged `main`.
`govulncheck` and `gosec` weren't run.

**Not tested:** real faces, accuracy, printed ID photos, phone cameras,
spoofing, Railway build or runtime, x86 speed.
