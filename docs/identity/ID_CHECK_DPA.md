# Data protection assessment: the ID check

> **Draft by an engineer. Not reviewed by a lawyer. Not legal advice.**
> November 30, 2026. Required before processing sensitive data under
> several state privacy laws where BetterGuests meets their thresholds,
> for example Connecticut (which since July 1, 2026 applies to anyone
> processing sensitive data, including government ID numbers), Virginia,
> Nebraska, Minnesota, Indiana, Kentucky, Louisiana (2027) and Vermont (2028).
> The optional selfie has its own assessment: `FACE_MATCH_DPA.md`.

## Processing

| Item | Detail |
| --- | --- |
| Purpose | Let a team member confirm a government ID was shown for an account, when a booking's risk calls for it (progressive verification) or a host requires it |
| Data | Photos of a license or state ID (front, and back only where its barcode may be read) or a passport page; the issuing state the person names |
| Machine reading | License barcode or passport MRZ read in memory; nothing from it stored; never read for NE, NH, OR, RI, TX or VA licenses, or when the person opts out |
| Kept | Photos until the decision (at most 7 days unreviewed); the result, document type, and for passports the issuing country and expiry month |
| Not kept | Name, document number, birth date, anything read from a barcode |
| Access | Reviewers only; every photo view is audited; hosts see only "ID reviewed" |
| Consent | A separate on-screen notice and checkbox for the ID check, apart from the Terms (accepting general terms is not consent under several laws) |

## Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Breach of stored ID photos (license numbers are breach-law data in every state) | Private bucket, short retention, deletion verified by the worker, access logging, written security program (`docs/security/WISP.md`) |
| License-scan statutes | State rules in `BARCODE_STATES.md` |
| Wrong rejection | A person decides every check; retry allowed |
| Face images in ID photos treated as biometric data (Washington's My Health My Data Act) | No face processing on ID photos unless the person opted in to the selfie (never offered in WA); consumer health data policy page |
| Use beyond the purpose | No export, no sharing, no host access to images |

## Conclusion

Proportionate for its purpose, provided the security program is in place
and counsel confirms the open items in `BARCODE_STATES.md`.
