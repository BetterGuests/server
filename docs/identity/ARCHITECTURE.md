# Native identity verification: architecture

> Persona and Stripe Identity were removed on 29 November 2026
> (`VENDOR_REMOVAL.md`). Passages about them describe the system before that.

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Engineering design |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Matches the code in the PRs (checked 29 Nov 2026). |
> | Not verified | Never run on Railway; no staging environment yet. |
> | Last updated | 29 November 2026 |

Status: **server built and tested, not deployed, not legally reviewed.** The
web UI is pending write access to BetterGuests/web. Nothing here is enabled for
real users. See `LEGAL_REVIEW_CHECKLIST.md` for the release gates.

## 1. What already exists (inspected on `main` @ `78e6dcc`)

| Area | What's there | Where |
|---|---|---|
| Provider ID checks | Persona (default) and Stripe Identity, chosen by `IDENTITY_PROVIDER`; webhooks verified by HMAC and Stripe's SDK | `internal/verification/{persona,stripeidentity,provider}.go` |
| Status model | `created → pending → needs_review → completed / failed / declined / expired`, plus `review_state` (`pending`/`cleared`/`rejected`), `revoked_at`, redaction and deletion requests | migrations 00006, 00019, 00020, 00024, 00034, 00039 |
| "Passed" definition | `status = 'completed' AND revoked_at IS NULL AND (review_state IS NULL OR review_state = 'cleared')` | `internal/verification/store.go` |
| Desktop-to-phone handoff | `?handoff=true` on start returns a provider link; the website shows it as a QR code | `internal/verification/{http,service}.go`, web `SandQr.svelte`, `lib/auth/qr.ts` |
| Manual review | Admin queue, ID preview, decide, overturn, erase | `internal/verification/{review,preview}.go`, web `routes/admin/identity-reviews` |
| In-house check (started) | AAMVA driver's-license barcode parser and a photo reader that shells out to `ZXingReader` | `internal/verification/{barcode,barcodephoto}.go`; **not wired to any route or service** |
| Test shortcut | ID skip, gated by `TEST_TIME_SKIP` (allow-list proposed in PR #3) | `internal/testskip` |
| Deployment pattern | One repo; each Railway service has its own `cmd/<name>` and `deploy/railway.<name>.json` | `RAILWAY.md`, `deploy/` |

No biometric processing exists in the server. Persona and Stripe Identity may
run selfie or face checks **on their side**, depending on template settings.
That's in scope for `BIPA_ASSESSMENT.md`.

## 2. Target architecture

```
 Browser (desktop)                          Browser (phone)
   │  start, consent, QR, live status          │  claim QR token, camera, upload, submit
   ▼                                           ▼
 Main API  (Server | betterguests, public)  ── authenticates the user (Clerk),
   │                                           applies rate limits, forwards
   │  private network only: http://identity-verification.railway.internal
   │  every request signed: HMAC-SHA256 over method, path, body hash,
   │  timestamp and account ID (IDENTITY_SERVICE_SECRET)
   ▼
 identity-verification  (new Railway service, no public domain)
   ├─ sessions, single-use QR tokens, state machine, audit events
   ├─ document intake: size and dimension limits, signature check,
   │  decode → re-encode (drops EXIF), decompression-bomb guard
   ├─ processing: AAMVA PDF417 (Jason's parser + ZXing), passport MRZ
   │  (ICAO 9303 TD3, check digits), expiry, cross-field checks,
   │  quality signals (blur, glare, crop)
   ├─ decision: never "verified" from automation alone → manual review
   ├─ deletion worker: removes document images when no longer needed
   └─ writes the outcome to app.identity_verifications (provider "native")
   │
   ├──► PostgreSQL: app.identity_* tables, RLS forced, column-level grants.
   │    Uses the existing betterguests_app role (a dedicated role is a
   │    follow-up that needs Railway database admin; see THREAT_MODEL.md)
   └──► Private bucket (separate from listing photos): documents under
        identity/<session>/…, server-side encryption, deleted automatically
```

Why a separate service (Jason: "server on a separate job on Railway"):

- **Blast radius.** Document images and the image and barcode decoders never
  run inside the public API process.
- **Credentials.** Only this service holds the document-bucket keys. The
  service secret is shared with the main API only. Identity tables are guarded
  by row-level security per account.
- **Resources.** Image decoding and ZXing are CPU and memory heavy. They scale
  and fail independently, so a decoder crash can't take bookings down.
- **Not public.** The service has no Railway domain. The main API is the only
  caller, over private networking.

## 3. Request flow

1. **Desktop start.** `POST /api/v1/identity/sessions` (main API, signed in).
   The user has already seen the disclosures and given consent, which is
   recorded with the policy version. The service creates a session
   (`awaiting_document`) and a **handoff token**: 32 random bytes, stored only
   as a SHA-256 hash, valid 10 minutes, single use, bound to session and
   account.
2. **QR.** The website renders `https://<site>/verify/continue#t=<token>`. The
   token sits in the URL **fragment**, so it never reaches server logs,
   proxies or analytics. No personal data is in the QR. A typed short code is
   the accessible alternative.
3. **Phone claim.** The phone signs in as the **same account** (Clerk). It
   calls `POST /api/v1/identity/sessions/claim` with the token. The service
   checks the hash, expiry, unused state and **account match**, then marks it
   used. A replay, or a different account, is refused and audited.
4. **Capture and upload.** The phone picks a document type (license, state
   ID, passport), captures with alignment guides and quality hints, and
   uploads each side through the main API (`…/sessions/{id}/upload`). Images
   are re-encoded server-side before storage.
5. **Submit.** `…/sessions/{id}/submit` is idempotent and locked per session.
   Processing runs. The session moves to `processing`, then `manual_review`
   or `rejected` (for example, expired or unreadable after retries).
6. **Live status.** The desktop polls `…/sessions/{id}/status`. It shows the
   state only, never document data.
7. **Review.** An admin decides in the existing ID-review screen. Approval
   writes a `completed` row to `app.identity_verifications` with provider
   `native`, so all existing "passed" checks keep working unchanged.
8. **Deletion.** The worker deletes document images after the decision (or
   when the session expires), within `DATA_RETENTION.md` limits. Only the
   minimal outcome record stays.

## 4. State machine (server-controlled)

```
not_started → awaiting_document → document_received → processing
                     │                    │                 │
                     ├── cancelled ◄──────┤                 ├─► manual_review ─► verified
                     └── expired  ◄───────┘                 │        │
                                                            └────────┴─► rejected
verified ─► revoked (admin)        rejected ─► awaiting_document (appeal / retry)
```

Transitions are checked inside one database transaction
(`SELECT … FOR UPDATE`). A client never sends a target state, and a request
that would make an invalid transition is refused.

## 5. Decisions

| Decision | Choice | Reason |
|---|---|---|
| Language | Go for the service and all logic; ZXing CLI (already used by Jason) for PDF417 | Matches the repo; no Python needed |
| OCR | Not used for decisions. MRZ text is read from a dedicated MRZ crop when available; otherwise manual review | General OCR on ID photos is error-prone and adds a large dependency. The MRZ and PDF417 carry the needed fields |
| Biometrics | **None with `IDENTITY_FACE_MATCH` off (the default).** On: face detection and a selfie-to-ID similarity score inside this service, as a hint to the reviewer. No liveness | Illinois BIPA (740 ILCS 14). See `BIPA_ASSESSMENT.md` § 6 |
| Ownership | **Not claimed by automation.** Assurance stops at "document reviewed" unless a legally approved ownership method is enabled | See `VERIFICATION_ASSURANCE.md` |
| Storage of document fields | Not persisted. Only the outcome, method, assurance level, document type, expiry month, issuing country/state and policy version are kept | Data minimisation; Illinois driver's-license restrictions (625 ILCS 5/6-117.1) |
| Fail mode | Fail closed: any error leaves the session not verified | Requirement 11 |
| Test shortcuts | The native service has none. Existing shortcuts are gated by the PR #3 allow-list | Requirement 11 |

## 6. Where the code is

| Piece | Location |
|---|---|
| Sessions, handoff, state machine, intake, MRZ, assessment, store, service | `internal/identity` |
| Document readers (ZXing PDF417, Tesseract MRZ band) | `internal/identity/reader.go` |
| Service HTTP API and signature check | `internal/identity/{http,servicesig}.go` |
| Deletion and expiry worker | `internal/identity/worker.go` |
| Service binary and Railway config | `cmd/identity`, `deploy/railway.identity.json` |
| Main API routes (signed forwarding) | `internal/identityproxy`, `routes.go` |
| Schema, RLS, approval and worker functions | `db/migrations/00083_native_identity.sql` |
| Docs | `docs/identity/*.md` (API_REFERENCE, VERIFICATION_ASSURANCE, THREAT_MODEL, RAILWAY_DEPLOYMENT, TESTING, REGULATORY_MATRIX, BIPA_ASSESSMENT, DATA_RETENTION, PRIVACY_IMPACT_ASSESSMENT, INCIDENT_RESPONSE, LEGAL_REVIEW_CHECKLIST) |

## 7. Selfie comparison (flag off by default)

| Step | What happens |
|---|---|
| Consent | `GET …/requirements` names the policy version. With the flag on and a state that is not blocked it also offers `native-id-face-2026-12-03`; the person chooses, and the document-only check stays available |
| Upload | A fourth side, `selfie`, for every document type. Accepted only with the flag on and a session that recorded the biometric version (service, store and row-level security each check). Same intake, bucket, key pattern and deletion as document photos |
| Submit | The selfie is required. After the document checks, the license front or passport page is compared with the selfie, inside the same 20-second deadline |
| Result | `face_status`, `face_score` (3 decimals) and `face_several_in_selfie` on the session. Shown only in the admin review item |
| Decision | Unchanged. No score approves or rejects anything |

**Engine.** `internal/facematch` runs the two OpenCV Zoo ONNX models (YuNet
detector, SFace recognizer) with a small interpreter written in Go, covering
only the operators those two files use. No cgo, no system libraries, no new
Go modules (the protobuf wire decoder was already a dependency). Chosen over
gocv, which needs a recent OpenCV in the build and runtime images, and ONNX
Runtime, which needs a native library; neither was available to verify. The
cost is that the interpreter is ours to maintain: outputs are checked against
OpenCV 5.1.0 on drawn pictures (`TESTING.md`). Replacing either model needs
that reference regenerated and may need new operators.

**Isolation.** Only `cmd/identity` imports `internal/facematch`
(`TestTheMainAPINeverLinksFaceComparison`). Selfie bytes pass through the main
API while it forwards the upload, as document photos do.

**Failure.** Two rules:

- **At startup, fail closed.** With the flag on, missing models, a checksum
  mismatch or a model that can't run stops the service, so no selfie is
  collected that can't be used.
- **Per check, degrade to no score.** An error, crash or timeout records
  `unavailable`; the check still goes to a person with its document result.
  Rejecting or blocking would punish people for our fault, and nothing can
  pass without a person anyway.

One comparison runs at a time; others wait inside their own deadline. A session
the worker rescues from a stuck `processing` state has no comparison.

**Reference settings.** Longest side 1280, detection score 0.8, overlap 0.3,
largest face, cosine similarity, suggested threshold 0.363. One difference from
`testlab/facematch.py`: if no face is found upright, the three other rotations
are tried, because intake drops the photo's orientation tag. An upside-down
photo can still be detected as upright and score falsely low.
