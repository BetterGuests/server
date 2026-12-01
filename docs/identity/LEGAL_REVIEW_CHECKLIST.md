# Release gates and legal review checklist

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Release gates |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. The legal gates in this file are open. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | Engineering gate statuses reflect the PRs as of 29 Nov 2026. |
> | Not verified | All legal gates; staging smoke test; accessibility audit. |
> | Last updated | 29 November 2026 |

The native ID check must not be enabled for real people until every gate is
checked by the named owner. Engineering can't check legal gates.

## Engineering gates

| Gate | Status | Evidence |
|---|---|---|
| Separate Railway service, private networking only | built, **not deployed** | `cmd/identity`, `deploy/railway.identity.json` |
| Internal calls authenticated (HMAC, replay window) | done | `TestServiceRefusesUnsignedOrReplayedRequests` |
| Server routes, server-side state machine | done | `API_REFERENCE.md`, `state.go` |
| Only an admin (not the subject) can verify | done | `TestNativeIdentitySelfReviewAndFailClosed` |
| Fail closed | done | `TestFailsClosedWhenTheServiceIsDownOrRedirects` |
| No biometric processing with `IDENTITY_FACE_MATCH` off (default) | done | `BIPA_ASSESSMENT.md` |
| Photos deleted after decision; review limit | done | worker tests |
| Legal holds and audit retention | done | `TestNativeIdentityLegalHoldsAndAuditRetention` |
| Photos deleted on account deletion | done | `TestNativeIdentityDeletedAccountsLoseTheirPhotos` |
| Desktop QR, mobile camera, passport option | built, off by default (`NATIVE_ID_CHECK`) | BetterGuests/web #7 |
| Disclosures and consent screen, policy version | built; wording needs counsel | web #7 `src/lib/identity/disclosure.ts` |
| Accessibility (WCAG 2.2 AA), upload alternative | built; axe-core automated audit: 0 violations on the real page; **manual screen-reader pass still needed** | web #7, TESTING.md |
| No analytics, session replay or Sentry on ID pages | done (analytics not loaded on ID pages; no Sentry or replay in the web app) | web #7 |
| Replay protection across replicas | done | `TestReplayIsRefusedAcrossReplicas` |
| Dedicated database role | **open** (needs Railway DB admin) | `THREAT_MODEL.md` |
| Dependency and secret scans clean | see `TESTING.md` | |
| Staging smoke test with synthetic documents | **not run** (no staging) | `RAILWAY_DEPLOYMENT.md` § 7 |

## Selfie comparison gates (all must close before `IDENTITY_FACE_MATCH` is on)

| Gate | Status |
|---|---|
| Off by default; distinct consent version enforced; no automatic decision | done, tested locally |
| Public BIPA § 15(a) retention and destruction policy | **open** |
| § 15(b) disclosure and written release wording, approved and shown before the camera | **open** |
| §§ 15(c)–(e) terms, processor terms, bucket encryption checked | **open** |
| Withdrawal of biometric consent after submission | **open**, not built |
| Liveness check, or a written decision to go without | **open**, not built |
| SFace training data licence settled | **open** |
| Accuracy measured on consented selfie and printed-ID pairs, across ages and skin tones | **open**, unmeasured |
| Washington, Colorado, Texas and other biometric laws | **open** |
| Reviewer guidance on reading the score | **open** |
| Run on the Railway image and on real phones | **open** |

## Questions for counsel

1. **BIPA.** Does a person visually reviewing an ID photo, with no software
   measuring the face, fall outside 740 ILCS 14 § 15? (`BIPA_ASSESSMENT.md` § 2)
2. **BIPA, vendors.** Are the live Persona / Stripe Identity templates using
   selfie, face match or liveness? If so, do the current notice, written
   release, public retention policy and vendor contracts meet § 15(a)–(e)?
3. **625 ILCS 5/6-117.1.** What retention for unreviewed photos is "strictly
   necessary" (default now 7 days)? Does sending license images to Persona or
   Stripe fit (c) "express permission" or (e) fraud detection?
4. **PIPA.** Are the security measures reasonable under § 45? Do the bucket
   host's terms include the required security provision?
5. **Back of license.** Is collecting it acceptable given only the barcode is
   needed?
6. **Disclosures.** Approve the consent wording and the "ID reviewed" claim
   (`VERIFICATION_ASSURANCE.md`).
7. **Retention.** Approve the proposed periods in `DATA_RETENTION.md`,
   including audit events (default 1 year) and backups.
8. **Other jurisdictions.** Which rows of `REGULATORY_MATRIX.md` marked "not
   retrieved" apply to BetterGuest's users (California, other states, EU/UK)?
9. **Assurance parity.** May features treat a native "ID reviewed" the same as
   a vendor check that includes selfie matching?
10. **Appeals.** Is starting a new check enough, or is a formal appeal record
    required?
11. **Face score.** Is it biometric information? It is now erased at the
    decision (migration 00098); confirm that is enough.
12. **Release.** What wording and form satisfies § 15(b), and what must happen
    when someone withdraws it?
13. **Bystanders.** Faces other than the person's are detected in memory; what
    follows?

## Sign-off

| Gate | Owner | Signed | Date |
|---|---|---|---|
| Engineering gates complete | | | |
| Legal questions 1–10 answered | qualified counsel | | |
| Selfie comparison gates and questions 11–13 | qualified counsel and company leadership | | |
| Disclosures approved for publication | counsel | | |
| Production deployment approved | company leadership | | |
