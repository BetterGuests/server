# Selfie comparison: where it's offered, and how long results are kept

> **Status:** code ready, **off** (`IDENTITY_FACE_MATCH` unset). **Not
> reviewed by a lawyer. Not legal advice.** Turning it on still needs the
> legal gates in `LEGAL_REVIEW_CHECKLIST.md`.

The selfie comparison (YuNet face detector, MIT; SFace face recognizer,
Apache-2.0; both from opencv_zoo, run in-process) measures faces. That makes
it biometric under several state laws, so it is:

1. **Optional.** The ID-only check is always the default. Declining the
   selfie never blocks booking or hosting (Colorado bars refusing service to
   people who decline biometrics).
2. **Never offered** to anyone who lives in, or is in, one of these states,
   or who is outside the US:

| State | Law | Why it's excluded |
| --- | --- | --- |
| Colorado | Colorado Privacy Act biometric amendments (HB24-1130, eff. 1 Jul 2025) | Written policy, retention schedule, consent rules, no refusing service |
| Illinois | Biometric Information Privacy Act, 740 ILCS 14 | Private lawsuits, $1,000-$5,000 per person; ID-check vendors and rental platforms have been sued |
| Maryland | Maryland Online Data Privacy Act (eff. 1 Oct 2025) | Biometric data only when "strictly necessary", even with consent; an optional selfie isn't |
| Texas | Capture or Use of Biometric Identifier Act, Bus. & Com. Code 503.001 | Attorney-general enforcement, up to $25,000 per violation |
| Washington | RCW 19.375 and the My Health My Data Act, RCW 19.373 | Face images themselves can be biometric data; private lawsuits |

   Outside the US, other rules (GDPR Article 9, Quebec's Act 25 and others)
   weren't reviewed.

3. **Checked twice.** The person answers where they live and where they are
   now (checked, never stored). Then, before any face is measured, a license
   or state ID must show an allowed US state in its barcode. If it doesn't
   (excluded, unreadable or Canadian), the status is `not_offered_region`,
   nothing is measured, and the selfie is deleted at once. A passport has no
   state; the person's answers decide.
4. **Erased at the decision.** Face measurements never leave memory. The
   score, the status and the several-faces flag are erased as soon as the
   check is decided (BIPA 15(a): destroy once the purpose is satisfied).
   Before migration 00097 they were kept up to 3 years. A legal hold still keeps them.
5. **Only a hint.** A team member decides every check; a score never passes
   or fails anyone.

Code: `internal/identity/face_regions.go`, `service.go` (`StartWithFace`,
`Submit`), migration 00097. Tests: `face_test.go`
(`TestTheFiveStatesAndNonUSAreNeverOffered`,
`TestTheIDsOwnStateDecidesBeforeAnyFaceIsMeasured`) and
`face_store_integration_test.go`
(`TestAnExcludedStatesIDIsNeverComparedAndItsSelfieIsDeletedAtOnce`).

## Still needed before turning it on

- A public biometric retention policy on the website (BIPA 15(a) requires
  one to be publicly available; the other states expect one too).
- Lawyer review of the consent text, the excluded-state list, and whether a
  similarity score is itself biometric information.
- An accuracy and bias check on real, consenting test users (FTC biometric
  policy statement, May 2023).
- Liveness: there is none. A printed photo of the right person can match.
  The reviewer must know that.
