# Illinois BIPA assessment: native identity check

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Legal research (draft, by an engineer) |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Statute text read from ilga.gov on 29 Nov 2026. |
> | Not verified | Case law status; whether human photo review is outside BIPA (counsel, question 1). |
> | Last updated | 29 November 2026 |

**Not legal advice.** This is an engineering assessment prepared for qualified
counsel. Nothing here concludes that BetterGuest complies with BIPA. Status:
**awaiting legal review.**

Statute text: 740 ILCS 14, retrieved 29 November 2026 from the Illinois
General Assembly (ilga.gov per-section pages for §§ 10, 15 and 20). § 10 and
§ 20 show "Source: P.A. 103-769, eff. 8-2-24". § 15 shows "P.A. 95-994, eff.
10-3-08".

## 1. What the statute covers

**Biometric identifier** (§ 10): "a retina or iris scan, fingerprint,
voiceprint, or scan of hand or face geometry". The definition **excludes**,
among other things, "writing samples, written signatures, **photographs**, …
demographic data, … or physical descriptions such as height, weight, hair
color, or eye color."

**Biometric information** (§ 10): "any information, regardless of how it is
captured, converted, stored, or shared, based on an individual's biometric
identifier used to identify an individual."

**Duties of a private entity** (§ 15):

| § | Duty |
|---|---|
| 15(a) | Public written retention and destruction policy. Destroy when the initial purpose is satisfied **or within 3 years of the last interaction, whichever is first**. |
| 15(b) | **Before** collecting: inform **in writing** that biometrics are collected, of the **specific purpose and length of term**, and receive a **written release** (§ 10: "informed written consent, electronic signature, or" employment release). |
| 15(c) | No selling, leasing, trading or otherwise profiting. |
| 15(d) | No disclosure without consent or the narrow exceptions. |
| 15(e) | Reasonable industry standard of care, at least as protective as for other confidential information. |

**Damages** (§ 20): per violation, $1,000 (negligent) or $5,000 (intentional
or reckless), or actual damages if greater, plus attorneys' fees. Since P.A.
103-769 (eff. 2 Aug 2024), repeated collection of the same identifier from the
same person by the same method is **one** violation of § 15(b), and repeated
disclosure to the same recipient is **one** violation of § 15(d).

## 2. Engineering position

The statute excludes "photographs" but covers a "scan of … face geometry".
Taking a photo of an ID card isn't, by itself, a biometric identifier.
**Measuring the face in that photo** (detection landmarks, embeddings,
selfie-to-ID matching, liveness from face movement) is the activity that
creates face geometry. Courts have treated automated face analysis of
photographs as within BIPA. Counsel should confirm the current case law.

So the native check, **with `IDENTITY_FACE_MATCH` off (the default), never computes
anything from a face**. Turning it on changes that; see § 6.

| Control | Where |
|---|---|
| With the flag off no face model is loaded and no face code runs; face code is confined to `internal/facematch` | `cmd/identity`, `TestSelfieUploadWithTheFlagOffAnswersAsBefore`, `TestTheMainAPINeverLinksFaceComparison` |
| The image pipeline only decodes, re-encodes, and measures **whole-image** blur, glare and brightness (no region of the face is located or measured) | `internal/identity/intake.go` (`measure`) |
| Data read is limited to the **PDF417 barcode** (license or state ID) and the **passport MRZ**, which are text | `internal/verification/barcode.go`, `internal/identity/mrz.go` |
| Automation never marks anyone verified; a trained person reviews | `internal/identity/state.go` (`TestOnlyAnAdminApprovalReachesVerified`) |
| With the flag off no selfie is requested or accepted | `TestNativeIdentitySelfieNeedsTheBiometricConsent` |
| A future biometric method must ship disabled behind a flag and requires legal sign-off plus every § 15 safeguard before enabling | `LEGAL_REVIEW_CHECKLIST.md` |

**Human review of the ID photo.** A reviewer looking at the photo on an ID
card is not, on its face, a "scan" of face geometry. Counsel should confirm
that manual visual review, with no software measuring the face, falls outside
§ 15. This assessment doesn't assume it does.

## 3. Existing vendor checks (Persona, Stripe Identity): open risk

Jason's current flow sends ID checks to Persona or Stripe Identity. Depending
on template settings, these vendors may run **selfie capture, face matching or
liveness**, which would be biometric identifiers collected or obtained
**on BetterGuest's behalf**. § 15(b) applies to an entity that collects,
captures "**or otherwise obtain[s]**" biometrics. Using a vendor is not, by
itself, a safe harbour.

Questions for counsel and the vendors:

1. Which Persona or Stripe templates are live? Do they include selfie,
   face-match or liveness steps?
2. Does BetterGuest show the § 15(b) written notice, purpose and term **before**
   the vendor flow, and capture a written or electronic release? (The existing
   `biometric_consent` compliance record suggests a consent step exists.
   Confirm its wording meets § 15(b).)
3. Is there a **public** § 15(a) retention schedule covering vendor-held data?
4. Do the vendor contracts restrict use, sale and disclosure (§§ 15(c), (d))?

With selfie comparison off, the native check avoids these questions by not
collecting biometrics. With it on, they apply to BetterGuest directly.

## 4. Related Illinois law: driver's license information (625 ILCS 5/6-117.1)

Retrieved 29 November 2026; source shows "P.A. 104-821, eff. 8-7-26".

- Information obtained from a driver's license "to identify … the holder …
  may be used only for purposes of identification … and **may not be
  maintained or stored for longer than what is strictly necessary**" (§ (a)).
- It "may not be sold, leased, or **otherwise provided to any third party**"
  (§ (a)). Exceptions include the holder's **express permission** (§ (c)) and
  transfers "for purposes of the detection or possible prosecution of criminal
  offenses or fraud" (§ (e)).
- Damages: actual damages, at least **$250 per violation**, plus fees (§ (b)).
- "Driver's license" includes a mobile driver's license (§ (g)).

Engineering response in the native check:

- License data (name, birth date, expiry, number, jurisdiction) is read in
  memory to check the document and is **not stored**. Only the outcome,
  document type, issuing jurisdiction, expiry month and policy version are kept
  (`DATA_RETENTION.md`).
- Images are deleted once the decision is made.
- Nothing from a license is sent to any third party: processing stays inside
  the identity-verification service.

**Open question for counsel:** the existing vendor flow sends license images
to Persona or Stripe. Does § (a)'s third-party restriction allow this with the
consent the product currently collects (§ (c) "express permission"), or under
§ (e) (fraud detection)?

## 5. Release gate

The native check may be enabled for Illinois residents only after counsel
signs off on sections 2 and 4 of this document. See `LEGAL_REVIEW_CHECKLIST.md`.

## 6. Selfie comparison (`IDENTITY_FACE_MATCH`): gates open

**Turning this on means BetterGuest itself collects face geometry. Treat BIPA
§ 15 as applying. Nothing here claims it is satisfied. Do not enable it for real
people.**

Who is measured: only a confirmed adult (an age confirmation at least 18
years back) who chooses the selfie check, says they live in **and are now in**
a state the selfie is offered in (every state except those in `IDENTITY_FACE_MATCH_BLOCKED_STATES` and MD and OR), and, for a license or state
ID, whose barcode names a listed state. BIPA and Washington's law reach data
captured in the state, so where the person is now matters as much as where
they live. MD and OR are never offered (`NeverFaceStates`, face_guards.go); CO, IL, TX and WA
are blocked by default until counsel clears them (`DefaultBlockedFaceStates`). An unreadable or
withheld barcode means no comparison, and that selfie is deleted at once.
The declared states are not stored. A passport names no state, so the
declarations are the only check there. No device location is collected.
Someone who declares a listed state while living or being elsewhere is a
residual risk for counsel.

What is computed: face position and five landmarks in the ID photo and selfie,
a 128-number template for each, and their cosine similarity. The detector also
runs on every face in the picture, including bystanders and an ID's secondary
portrait.

| Item | Handling |
|---|---|
| Face templates and landmarks | Held in memory for one comparison, overwritten where the code holds the buffer, never stored or logged. Go gives no guarantee that every copy is wiped from memory |
| Score, status, several-faces flag | Stored on the session. Assume the score is **biometric information** (§ 10) until counsel says otherwise |
| Selfie photo | Same bucket, deletion, review limit, legal hold and account deletion as ID photos |

| § 15 | Built | Open |
|---|---|---|
| (a) public retention and destruction policy | Photos deleted after the decision; score, status and several-faces flag erased at the first cleanup after the decision (migration 00098), when the purpose is satisfied | **No public policy is published** (web #9 adds /biometric-policy). A legal hold suspends erasure. Backups |
| (b) notice and written release before collection | A distinct policy version, `native-id-face-2026-12-03`, required before a selfie is accepted; version and time recorded | **The disclosure and release wording doesn't exist or isn't approved.** Whether a checkbox is a sufficient release. Withdrawal while waiting for review is built (migration 00108): the check ends and photos and score are deleted at once |
| (c) no profit | No sale or sharing in code | Policy statement and terms |
| (d) no disclosure | No third party receives photos, templates or scores from this check; the bucket and database hosts process them | Processor terms |
| (e) reasonable care | Isolated service, private bucket, audited views | Dedicated database role: the main API's role can read the score. Bucket encryption is a bucket setting, not verified. No independent security test |

Also open: **no liveness check**; the **SFace training data licence is
unstated** by its source (the model files are published as MIT for YuNet and
Apache 2.0 for SFace); **accuracy on selfie against printed ID photo is
unmeasured**, including differences across demographic groups.
