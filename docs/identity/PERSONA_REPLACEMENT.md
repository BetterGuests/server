# Replacing Persona with the native ID check

> **Selfie comparison** (`IDENTITY_FACE_MATCH`, added 29 Nov 2026) is **off by default,
> not deployed and not legally reviewed**. Unless a passage names it, statements here
> describe the check with that flag off. See `BIPA_ASSESSMENT.md` § 6.

> **Document status**
>
> | | |
> |---|---|
> | Type | Migration plan (draft) |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off, `NATIVE_ID_CHECK_ONLY` unset). |
> | Verified | The switch and the re-verification fix are tested (`TestNativeOnlyNeedsTheNativeService`, `TestVendorCheckRetiredPointsToTheNativeCheck`, `TestNativeIdentityStaleApprovalCanVerifyAgain`). |
> | Not verified | Never run on staging. What Persona still holds for past checks must be confirmed with Persona. |
> | Last updated | 29 November 2026 |

## Why

The native check exists to replace Persona (and Stripe Identity). Vendor
checks that use a selfie or face match are the main legal exposure found in
`REGULATORY_MATRIX.md`: Illinois BIPA (ID-verification vendors have been
sued; Onfido settled for $28.5 million), the Washington My Health My Data Act
and the Colorado biometric amendment. With selfie comparison off, the native check computes nothing from
faces and keeps no license data.

## What changes for people

| Who | Before | After the switch |
|---|---|---|
| Someone verifying for the first time | Persona flow at `/verify` | Native check at `/verify/id` (`/verify` redirects there) |
| Someone with a Persona check in progress | Finishes in Persona | Still finishes: the Persona webhooks stay on |
| Someone already verified with Persona | Verified | Still verified until the approval is a year old (`verification.ReverifyAfter`), then asked to verify again with the native check |
| Someone whose native approval is a year old | n/a | Can start a new native check (fixed in #28; before, a past approval blocked it) |

## What changes in assurance

A native pass means **"a BetterGuest team member reviewed a government
ID"** (`VERIFICATION_ASSURANCE.md`). Persona templates may also have matched a
selfie to the ID. Native checks don't establish that the person holding the ID
is its owner. Product copy must not claim more.

Also: native checks store **no names**. Persona did, and the property-proof
auto-approval compares a host's ID name with the proof document
(`internal/proofs`). With native checks, those proofs go to manual review.

## Switch-over steps (each needs Jason's go-ahead)

1. Legal gates in `LEGAL_REVIEW_CHECKLIST.md` closed, or Jason's written
   decision to proceed without counsel.
2. Deploy the identity service and set `IDENTITY_SERVICE_URL` and
   `IDENTITY_SERVICE_SECRET` on the API (`RAILWAY_DEPLOYMENT.md`).
3. Staging smoke test with synthetic documents (`RAILWAY_DEPLOYMENT.md` § 7).
4. Website: `NATIVE_ID_CHECK=on`. `/verify` now sends people to `/verify/id`.
5. API: `NATIVE_ID_CHECK_ONLY=true`. New Persona/Stripe checks get 410 with
   code `use_native_id_check`; webhooks keep working. The API refuses to start
   with this set if the native service isn't configured, so nobody is left
   without a way to verify.
6. After the last in-flight Persona check has finished (Persona checks
   expire within days), remove the Persona template and keys.

## Data Persona still holds

- The existing redaction worker (`internal/verification/redaction.go`) asks
  Persona to redact completed inquiries after `ID_RETENTION_DAYS`. Keep it
  running until every past Persona inquiry is redacted, even after the switch.
- Ask Persona in writing to confirm deletion of all BetterGuest inquiry data,
  including selfies and face templates if any were collected, and keep the
  confirmation. This limits BIPA § 15(a) exposure for past data.

## Rollback

Unset `NATIVE_ID_CHECK_ONLY` (Persona starts again) and set
`NATIVE_ID_CHECK=off` on the website (`/verify` shows Persona again). Native
verifications already granted keep counting.
