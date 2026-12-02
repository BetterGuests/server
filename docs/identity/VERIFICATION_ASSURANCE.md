# Verification assurance model

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Product and engineering policy |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. The user-facing wording it allows needs counsel's approval. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | "Only an admin approval reaches verified" is enforced in code and tested. |
> | Not verified | Whether "ID reviewed" is an acceptable claim (counsel, question 6). |
> | Last updated | 29 November 2026 |

What each stage of the native ID check establishes, and what it doesn't. The
product may only claim what the stage it reached supports.

## Levels

| Level | Set by | Means | Doesn't mean |
|---|---|---|---|
| `none` | session start | Consent given for policy `native-id-2026-11-29` | Anything about a document |
| `document_received` | upload + submit | Photos of every side arrived, passed file checks, were re-encoded | That they show a real ID |
| `document_readable` | automation | The PDF417 barcode (license/state ID) or passport MRZ was read | That the data is valid or genuine |
| `format_validated` | automation | Barcode fields are consistent and the document is current, or every MRZ check digit matches and it's current | **That the document is genuine, or that the person presenting it owns it** |
| `selfie_compared` | automation, only with `IDENTITY_FACE_MATCH` on and biometric consent | `format_validated`, and a similarity score between the selfie and the ID photo was computed for the reviewer | **That the faces match** (a very low score reaches this level too), that a live person took the selfie, or any of the above |
| `verified` (state) | **an admin's approval only** | A trained reviewer looked at the document photos and found no reason to reject | That BetterGuest confirmed identity against any government database (it didn't), or that the person is the rightful holder (see below) |

`Assess` (`internal/identity/assess.go`) never returns a verified result.
`Transition` allows `verified` only through `ActionApprove`, and the database
allows it only for an admin who isn't the subject
(`TestOnlyAnAdminApprovalReachesVerified`, `TestNativeIdentitySelfReviewAndFailClosed`).

## Ownership

Nothing in the native check establishes that the presenter is the document's
rightful holder. The usual automated method, matching a selfie to the ID photo,
is face geometry under Illinois BIPA (`BIPA_ASSESSMENT.md`). It is built behind
`IDENTITY_FACE_MATCH`, **off by default**, and does not establish ownership either.

So a native `verified` result means **"document reviewed by BetterGuest"**, not
"identity proven". Product copy must say that. For example:

> ✓ ID reviewed. A BetterGuest team member reviewed a government ID for this account.

Not: "identity verified", "background checked", "confirmed by the government",
or anything implying the ID was checked against official records.

Any future ownership method (selfie match, liveness, NFC chip reading with
passive authentication, or a government data service) must:

1. ship disabled behind its own flag;
2. pass `LEGAL_REVIEW_CHECKLIST.md` gates, including every BIPA § 15 safeguard if
   it touches biometrics;
3. add a new assurance level here before any copy refers to it.

## Selfie comparison

With the flag on, the reviewer sees the selfie, the ID and a score. It is a
hint. It never approves, rejects, orders the queue or changes review reasons.

| Limit | Detail |
|---|---|
| No liveness | A photo of a photo, a screen or a generated face is not detected |
| Accuracy unmeasured | No measurement exists for selfie against a small printed ID photo, or across ages and skin tones. 0.363 is OpenCV's value for ordinary photo pairs |
| Training data | The SFace model's sources don't state the licence of its training data |
| Reviewer reliance | Reviewers must judge the photos themselves; a high score is not proof and a low one is not fraud |

Allowed copy stays "ID reviewed". Nothing may say "face verified", "selfie
verified", "identity proven" or "liveness checked". The flag may be turned on
only after the gates in `LEGAL_REVIEW_CHECKLIST.md`.

## Equivalence with vendor checks

A native approval writes an `identity_verifications` row (`native_<session>`,
`completed`, `cleared`), so it passes the same `passedVerification` test as a
Persona or Stripe Identity check. **These are not the same assurance:** vendor
templates may include selfie and liveness steps. If any feature should require
the stronger level, it must check the provider prefix, not just "passed".
This is an open product decision (see `LEGAL_REVIEW_CHECKLIST.md`).

## Signals kept for reviewers

The face columns hold only a status, a score and whether several faces were in
the selfie. `signals` stores only non-identifying results: `barcode_read`, `mrz_read`,
`mrz_checks_pass`, `mrz_failed_fields` (field names, not values),
`fields_consistent`, `quality_problems`. For passports, the issuing country
and expiry **month** are kept for the reviewer. Nothing read from a license
barcode is kept (California Civ. Code 1798.90.1, Texas Transp. Code 521.126).

## Tampering

Automation doesn't detect tampering beyond MRZ check-digit mismatches and
inconsistent barcode fields. Reviewers judge visual signs and use
`suspected_tampering`. Don't describe the check as fraud-proof.
