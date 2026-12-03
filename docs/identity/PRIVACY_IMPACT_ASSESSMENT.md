# Privacy impact assessment: native ID check

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Privacy impact assessment (draft) |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Describes the built system. |
> | Not verified | **Not signed off**: the sign-off table is empty. |
> | Last updated | 29 November 2026 |

**Draft for legal and privacy review.** Structured so it can be extended into
a GDPR Article 35 DPIA if EU/UK users are verified.

## 1. Processing

| | |
|---|---|
| Purpose | Let guests and hosts show a BetterGuest team member a government ID, so the marketplace can require reviewed identity for bookings and hosting |
| People | Guests and hosts who choose or are required to verify |
| Data collected | Photos of a driver's license (front and back), state ID (front and back) or passport data page |
| Data derived (memory only) | Barcode or MRZ fields: name, document number, birth date, expiry, issuer |
| Data retained | Outcome, assurance level, review reasons, non-identifying signals, document type, issuer, expiry month, policy version, consent time, reviewer, audit trail. Photos only until a decision (`DATA_RETENTION.md`) |
| Recipients | BetterGuest admins (reviewers). **No third parties**: processing runs inside BetterGuest's own Railway service; storage is BetterGuest's private bucket (the bucket host is a processor) |
| Not done | Biometrics, selfie, face matching, liveness, government database checks, AI/LLM analysis, analytics on ID pages |

## 2. Necessity and proportionality

- **Minimisation.** Document fields are read only to grade readability and
  expiry. None are stored. Only the expiry month is kept, not the day.
- **Alternatives considered.** Vendor checks (already in the product) send ID
  images and possibly biometrics to Persona or Stripe. The native check keeps
  images in-house and avoids biometrics, at the cost of no ownership
  assurance (`VERIFICATION_ASSURANCE.md`).
- **Back side of licenses.** Needed for the PDF417 barcode, which is the only
  machine-readable source on US licenses. Counsel: confirm it's acceptable to
  collect.

## 3. Risks to people

| Risk | Likelihood | Severity | Mitigation | Residual |
|---|---|---|---|---|
| Breach of ID photos | low | high | private bucket, separate credentials, isolated service, deletion within seconds of decision | low while queues stay short |
| Over-retention | medium | medium | worker plus lifecycle backstop; review limit; deleted accounts' photos removed | backups age out on their own schedule |
| Wrongful rejection (poor camera, disability, unfamiliar format, name variants) | medium | medium | nothing is auto-rejected; reasons go to a person; retry and appeal by starting again | depends on reviewer training |
| Misleading assurance | medium | medium | copy rules in `VERIFICATION_ASSURANCE.md` | needs UI review |
| Reviewer misuse | low | high | admin-only, own-check refusal, every view audited, no export | audit review must be routine |
| Function creep (biometrics later) | low | high | release gate in `LEGAL_REVIEW_CHECKLIST.md` | governance |
| Selfie comparison turned on early | low | high | off by default, separate consent version, open gates | the flag is one variable |
| Score misleads a reviewer or differs by group | unmeasured | high | hint only, person decides | **not assessed** |
| Spoofed selfie | unmeasured | medium | none: no liveness | **open** |
| Discrimination | low | high | no protected characteristics used; sex and nationality from the MRZ aren't stored or used | reviewer guidance needed |

## 4. People's rights

| Right | Mechanism | Status |
|---|---|---|
| Notice before collection | disclosure screen before the camera; policy version recorded | web UI (local branch, pending web access) |
| Consent specific to this check | `consent: true` + current `policy_version` required; general terms acceptance isn't enough | server done |
| Withdraw / stop | cancel before submit; photos deleted | server done |
| Access | session status shows state, reasons, document type, expiry month | server done |
| Correction / appeal | start a new check after rejection; contact support | partial: no formal appeal record yet |
| Deletion | account deletion closes sessions and deletes photos | server done; metadata erasure is a counsel question |

## 5. Sign-off

| Role | Name | Date | Decision |
|---|---|---|---|
| Engineering | | | |
| Privacy / legal counsel | | | |
| Leadership | | | |

## Selfie comparison

With `IDENTITY_FACE_MATCH` on, the rows above that say biometrics, selfie and
face matching are not done no longer hold: a selfie is collected, face templates
are computed in memory, and a score is stored (`BIPA_ASSESSMENT.md` § 6,
`DATA_RETENTION.md`). **This assessment has not been completed for that mode.**
