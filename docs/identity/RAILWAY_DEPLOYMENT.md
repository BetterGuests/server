# Deploying the identity-verification service

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Operations runbook (draft) |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Settings match what the code reads. |
> | Not verified | **Never executed.** No staging deploy, alerts not set up. |
> | Last updated | 29 November 2026 |

**Nothing here has been deployed.** Each step needs Jason's authorization.
Do staging first; production only after `LEGAL_REVIEW_CHECKLIST.md` is signed off.

## 1. Bucket

Create a **new private bucket** (for example "Identity | betterguests"),
separate from the listing-photo bucket:

- private, no public access, server-side encryption on;
- an access key scoped to this bucket only;
- a lifecycle rule that expires objects under `identity/` after **30 days**
  (backstop: the worker is woken at every decision, cancel and withdrawal and deletes within seconds; its 5-minute timer retries failures);
- versioning **off**, or with noncurrent versions expired after 1 day, so
  deletions aren't kept as old versions.

## 2. Migration

Run migrations (the existing `migrate` service) through `00083_native_identity.sql`.
It only adds tables, policies and functions; nothing existing changes except
one new migrator insert policy on `identity_verifications` limited to
`native_` rows.

## 3. Service

New Railway service `identity-verification` from this repo:

- Config file: `deploy/railway.identity.json` (fetches and verifies the face models, builds
  `./cmd/identity` with them, health check `/ready`).
- **No public domain.** Private networking only.
- Replicas: 1 to start; more are safe (request nonces are shared through the database).
- Resources: start at 1 vCPU / 1 GB (image decoding, ZXing and Tesseract).
- The build image already installs `zxing-cpp-tools` and `tesseract-ocr` (`railpack.json`).

Variables:

| Variable | Value |
|---|---|
| `DATABASE_URL` | the `betterguests_app` connection string (same role as the API) |
| `DB_EXPECTED_ROLE` | `betterguests_app` |
| `IDENTITY_SERVICE_SECRET` | 64 random characters, shared only with the API service |
| `IDENTITY_S3_ENDPOINT`, `IDENTITY_S3_BUCKET`, `IDENTITY_S3_ACCESS_KEY_ID`, `IDENTITY_S3_SECRET_ACCESS_KEY` | the new bucket (and `IDENTITY_S3_REGION`, `IDENTITY_S3_URL_STYLE` if needed) |
| `IDENTITY_REVIEW_LIMIT_DAYS` | leave unset (default 7; allowed 1–90) |
| `IDENTITY_AUDIT_RETENTION_DAYS` | leave unset (default 365; allowed 365–3650) |
| `PORT` | set by Railway |
| `IDENTITY_FACE_MATCH` | set `false` or leave unset. The selfie is off in every state by decision (30 Nov 2026): the code ignores `true` and logs a warning (`selfieCheckAllowed` in `cmd/identity/main.go`) |
| `IDENTITY_FACE_MATCH_BLOCKED_STATES` | optional, used when the flag is on: two-letter US states where the selfie stays off, e.g. `CO,IL,TX,WA`. Unset means CO, IL, TX and WA; `none` means no extra states. MD and OR are always blocked. The selfie is offered only when the person lives in and is now in an unblocked state and has confirmed they are 18 or older. Everyone else gets the document-only check |
| `IDENTITY_FACE_MODEL_DIR` | leave unset; the models are built into the binary. For local runs only |

Don't give this service `S3_*`, Stripe, Persona, Clerk, Resend or PMS keys.

### Selfie comparison

The build command is
`go run ./cmd/facemodels && go build -tags facemodels -o identity ./cmd/identity`.

- `cmd/facemodels` downloads two files from the OpenCV Zoo on GitHub
  (about 39 MB) and fails the build unless their SHA-256 checksums match. This
  runs on every build, flag on or off, so a build needs GitHub to be reachable
  and the files unchanged. A failed build leaves the running deployment in place.
- The binary grows by about 39 MB. No apt packages or cgo are needed.
- Apply migrations `00090_native_identity_face_match.sql` and `00108_withdraw_check_in_review.sql` before this code runs.
- Turning on (not planned; off in every state by decision): a lawyer's sign-off,
  change `selfieCheckAllowed` to `true` in code, ship the website's selfie step
  and disclosure, then set `IDENTITY_FACE_MATCH=true` and, once counsel clears states, `IDENTITY_FACE_MATCH_BLOCKED_STATES`. The log
  shows `Face comparison is on` with the number of states offered. A bad value or unusable models stops the service.
- Deploy the main API and this service before the website's state question.
- Local run: `go run ./cmd/facemodels` (or `-from <folder>` with copies), then
  run the service with `IDENTITY_FACE_MATCH=true` and
  `IDENTITY_FACE_MODEL_DIR=internal/facematch/models`.
- Memory: about 330 MB peak for one comparison of two 12-megapixel photos in a
  local test, on top of the service's other work. Time on Apple M4: about 1.1 s
  on one core. Not measured on Railway.

## 4. Main API

On the API service:

| Variable | Value |
|---|---|
| `IDENTITY_SERVICE_URL` | `http://identity-verification.railway.internal:<PORT>` |
| `IDENTITY_SERVICE_SECRET` | same value as the service |

Both or neither: the API refuses to start with only one. Without them, the
`/api/v1/identity/*` routes don't exist (404).

## 5. Monitoring

Logs are JSON (`level`, `message`). Alert on:

| Signal | Rule |
|---|---|
| Availability | Railway health check failing on `/ready` |
| Failed deletions | any `message = "ID documents could not be deleted"` or `"ID document cleanup failed"` |
| Service unreachable from the API | `message = "ID check service unreachable"` (API logs) |
| Unsigned calls | more than 5 `"Refused an unsigned identity request"` in 10 min (someone on the private network is probing) |
| Processing failures | rate of `"ID check processing failed; sending to manual review"` |
| Comparisons failing (flag on) | rate of `"Face comparison unavailable; the reviewer gets no score"` |
| Review backlog | count of `identity_sessions` in `manual_review` older than 3 days (database query; no PII) |
| Latency, CPU, memory | Railway metrics on the service |

None of these logs contain document data; keep it that way when adding more.

## 6. Rollback

| Change | How |
|---|---|
| Disable selfie comparison | unset `IDENTITY_FACE_MATCH` and redeploy the identity service. Stored selfies and scores still follow retention |
| Disable the feature | remove `IDENTITY_SERVICE_URL` and `IDENTITY_SERVICE_SECRET` from the API and redeploy: routes disappear. Existing native verifications keep counting. |
| Stop the service | scale `identity-verification` to 0. The API returns 503; nothing is approved. |
| Code | revert the PRs in reverse order (review, API routes, service, store). |
| Schema | `goose down` past 00083 **only after** deciding what to do with any native `identity_verifications` rows: dropping the tables doesn't remove them. |

## 7. Staging smoke test

With synthetic documents only (never a real ID in staging):

1. Start on desktop, scan the QR on a phone signed in as the same account.
2. Try the QR on a second account: it must fail.
3. Upload front and back (license) or the passport page, submit.
4. As an admin (not the same account), approve; confirm the account passes
   existing ID-gated actions.
5. Wait one worker run; confirm the photos are gone from the bucket.
