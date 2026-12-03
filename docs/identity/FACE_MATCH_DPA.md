# Data protection assessment: optional selfie comparison

> **Draft by an engineer. Not reviewed by a lawyer. Not legal advice.**
> Prepared 30 Nov 2026 for the `IDENTITY_FACE_MATCH` feature. **Decision (30 Nov
> 2026): the selfie comparison is off in every state, Arizona included.** Server
> #35 locks it off in code (`selfieCheckAllowed = false`), whatever
> `IDENTITY_FACE_MATCH` says. Production was switched off on 1 Dec 2026
> (`IDENTITY_FACE_MATCH=false` on the identity-verification service; before
> that it ran for Arizona only). This assessment applies only
> if it is ever turned on again. State privacy laws that cover biometric data as "sensitive data"
> require an assessment like this before processing it (for example Va. Code
> 59.1-580, Conn. Gen. Stat. 42-522, Or. Rev. Stat. 646A.586, and the
> equivalents in Delaware, Indiana, Kentucky, Minnesota, Montana, Nebraska,
> New Hampshire, New Jersey, Rhode Island and Tennessee), where BetterGuests
> meets their thresholds. Review it with counsel and again whenever the
> feature changes.

## 1. What is processed, and why

| Item | Detail |
| --- | --- |
| Purpose | Help a team member decide whether the person submitting an ID is its owner. The only purpose; never marketing, profiling, tracking or sale. |
| Data | A selfie photo; the ID photo already collected; face measurements computed from both. |
| Kept | Face measurements: never stored (memory only, one comparison). The similarity score, whether a comparison ran, and whether several faces were in the selfie: until the check is decided, then erased. Selfie photo: deleted with the ID photos after the decision (at most 7 days unreviewed). A legal hold can extend these. |
| Who sees it | The person and BetterGuests reviewers. No third party: the models run inside BetterGuests' own service. |
| Who is eligible | Adults (confirmed 18+) who choose it, who live in and are now in a state where the selfie is offered (not MD, OR, or a state in `IDENTITY_FACE_MATCH_BLOCKED_STATES`), and whose license barcode names a listed state (a passport relies on the two answers). |
| Excluded | Maryland and Oregon always; Colorado, Illinois, Texas and Washington until counsel clears them (`IDENTITY_FACE_MATCH_BLOCKED_STATES`). Everyone outside the US, and minors. See `FACE_MATCH_REGIONS.md`. |

## 2. Benefits

- Better protection for hosts and guests: catches an ID used by someone other than its owner.
- Faster, more consistent reviews: the reviewer gets a hint instead of eyeballing alone.
- The guest chooses it; nothing changes for people who don't.

## 3. Risks to the people involved

| Risk | Likelihood | Severity | Mitigation |
| --- | --- | --- | --- |
| Breach exposes face data | Low | High | No templates stored; selfie deleted after the decision; private bucket; row-level security; audit trail of every view |
| Wrong "no match" leads to unfair refusal | Medium | Medium | A person decides every check; a low score is a hint, never a rejection; ID-only path always open |
| Accuracy differs by skin tone, age or sex | Unknown | Medium | Not yet measured (see 5); the score never decides alone; reviewers told it can be wrong |
| Spoofing with a printed photo | Medium | Medium | No liveness check; reviewers told; ID-only checks are no weaker than today |
| Collecting from someone in an excluded state | Low | High | Both location answers must be listed states; a license's barcode state must be listed before any measurement; an unmeasured selfie is deleted at once |
| Collecting from a minor | Low | High | Only accounts with a confirmed adult birth date; the database refuses birth dates under 18 |
| Pressure to consent | Low | Medium | Optional, separate consent, can switch to ID-only at any time before sending; declining never blocks booking or hosting |
| Use beyond the purpose | Low | High | Code paths exist only for the comparison; no export; written policy forbids sale or other use |

## 4. Consumer rights

- **Consent:** separate, opt-in, before any collection; the consent text
  names the purpose, retention and that it's an electronic signature (the
  version and time are recorded on the check).
- **Withdraw:** before sending, switch to ID-only; after, results are erased
  at the decision anyway. Deleting the account deletes everything left.
- **Access and deletion requests:** answered with the rest of the account
  data (support contact in the privacy policy).
- **Appeal:** a refused check can be retried; a person decided it.

## 5. Open items before turning it on

- [ ] Counsel reviews this assessment, the consent text and the public
      policy page.
- [ ] Accuracy and bias test with consenting adult testers across skin
      tones, ages and sexes (FTC Policy Statement on Biometric Information,
      May 2023). Record false-match and false-non-match rates; set reviewer
      guidance from them.
- [ ] Publish the Biometric Data Policy page (web #9) and link it from the
      privacy policy.
- [ ] Re-run this assessment yearly and on any change.

## 6. Conclusion

With the exclusions, the adult-only rule, the optional design, no stored
templates and erasure at the decision, the benefits can outweigh the
risks, **provided the open items in section 5 are done first**.
