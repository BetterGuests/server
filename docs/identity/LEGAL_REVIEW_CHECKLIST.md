# Release gates and legal review checklist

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
| No biometric processing | done | `BIPA_ASSESSMENT.md` |
| Photos deleted after decision; review limit | done | worker tests |
| Legal holds and audit retention | done | `TestNativeIdentityLegalHoldsAndAuditRetention` |
| Photos deleted on account deletion | done | `TestNativeIdentityDeletedAccountsLoseTheirPhotos` |
| Desktop QR, mobile camera, passport option | built, off by default (`NATIVE_ID_CHECK`) | BetterGuests/web #7 |
| Disclosures and consent screen, policy version | built; wording needs counsel | web #7 `src/lib/identity/disclosure.ts` |
| Accessibility (WCAG 2.2 AA), upload alternative | built; **not yet audited** with a screen reader | web #7 |
| No analytics, session replay or Sentry on ID pages | done (analytics not loaded on ID pages; no Sentry or replay in the web app) | web #7 |
| Replay protection across replicas | done | `TestReplayIsRefusedAcrossReplicas` |
| Dedicated database role | **open** (needs Railway DB admin) | `THREAT_MODEL.md` |
| Dependency and secret scans clean | see `TESTING.md` | |
| Staging smoke test with synthetic documents | **not run** (no staging) | `RAILWAY_DEPLOYMENT.md` § 7 |

## Questions for counsel

1. **BIPA.** Does a person visually reviewing an ID photo, with no software
   measuring the face, fall outside 740 ILCS 14 § 15? (`BIPA_ASSESSMENT.md` § 2)
2. **BIPA, vendors.** Are the live Persona / Stripe Identity templates using
   selfie, face match or liveness? If so, do the current notice, written
   release, public retention policy and vendor contracts meet § 15(a)–(e)?
3. **625 ILCS 5/6-117.1.** What retention for unreviewed photos is "strictly
   necessary" (proposed 30 days)? Does sending license images to Persona or
   Stripe fit (c) "express permission" or (e) fraud detection?
4. **PIPA.** Are the security measures reasonable under § 45? Do the bucket
   host's terms include the required security provision?
5. **Back of license.** Is collecting it acceptable given only the barcode is
   needed?
6. **Disclosures.** Approve the consent wording and the "ID reviewed" claim
   (`VERIFICATION_ASSURANCE.md`).
7. **Retention.** Approve the proposed periods in `DATA_RETENTION.md`,
   including audit events (3 years) and backups.
8. **Other jurisdictions.** Which rows of `REGULATORY_MATRIX.md` marked "not
   retrieved" apply to BetterGuest's users (California, other states, EU/UK)?
9. **Assurance parity.** May features treat a native "ID reviewed" the same as
   a vendor check that includes selfie matching?
10. **Appeals.** Is starting a new check enough, or is a formal appeal record
    required?

## Sign-off

| Gate | Owner | Signed | Date |
|---|---|---|---|
| Engineering gates complete | | | |
| Legal questions 1–10 answered | qualified counsel | | |
| Disclosures approved for publication | counsel | | |
| Production deployment approved | company leadership | | |
