# Regulatory matrix: native ID check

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
> | Verified | Quotes marked "statute text" were read from official sites or verbatim mirrors on the dates shown. |
> | Not verified | Rows marked "secondary" or "not retrieved"; whether any law applies to BetterGuest is for counsel. |
> | Last updated | 29 November 2026 |

**Not legal advice. Nothing here is a finding of compliance.** It's an
engineering map of which laws touch the ID check, what the code does about
each, and what's still open. Updated 29 November 2026.

**How sources were checked.** "Statute text" means the section was read from
the official legislature site or a verbatim mirror (public.law) on the date
shown. "Secondary" means only law-firm or press summaries were read; verify
before relying on it.

## Summary for BetterGuest

| Law | Applies to the native check? | Status |
|---|---|---|
| Illinois BIPA | Flag off: no face geometry is computed. **Selfie comparison on: assume yes** | Low with the flag off; **gates open** for selfie comparison; past vendor data remains |
| Illinois driver's-license law (625 ILCS 5/6-117.1) | Yes | Met by design: no license data stored, photos deleted after review |
| Illinois PIPA (815 ILCS 530) | Yes | Security and breach-notice duties; operational |
| California Civ. Code 1798.90.1 (license "swipe" law) | Yes, if Californians use a California license | Purpose fits; no barcode data kept (this PR) |
| Texas Transp. Code 521.126 | Yes, for Texas licenses | Barcode never read (BARCODE_STATES.md). The (e)(1) exception reads "identification verification of an individual or check verification at the point of sale for a purchase of a good or service by check", so it may not cover an online booking; the separate database bar in (b)(2) applies either way |
| CCPA/CPRA | Probably not yet (revenue threshold) | Re-check as the company grows |
| Colorado biometric amendment (HB24-1130) | No for native (no biometrics) | Vendor checks: check |
| Washington My Health My Data Act | No for native (no biometrics) | **Vendor selfie checks: check** |
| Texas TDPSA | Small-business exemption likely | No sale of data, so the sale rule isn't triggered |
| FTC Act § 5 + FTC biometric policy statement | Yes (claims and security) | Copy rules in VERIFICATION_ASSURANCE.md |
| ADA Title III / WCAG 2.2 | Likely (website accessibility) | Built for it; needs a screen-reader audit |
| GDPR | Only if EU/UK residents verify | Not assessed |

## Illinois

### Biometric Information Privacy Act, 740 ILCS 14

- **Statute text** (ilga.gov, 29 Nov 2026): §§ 10, 15, 20. A "biometric
  identifier" includes a "scan of … face geometry" and excludes "photographs".
  § 15(b) requires written notice and a written release **before** collection.
  § 20: $1,000 negligent / $5,000 intentional or reckless per violation.
- **2024 amendment** (P.A. 103-769, eff. 2 Aug 2024): repeated collection from
  the same person by the same method is one violation; electronic signatures
  count as a written release. **Secondary:** the Seventh Circuit held in April
  2026 that the damages change applies to cases pending when it took effect
  ([Paul Hastings](https://www.paulhastings.com/insights/ph-privacy/7th-circuit-confirms-bipa-amendment-has-retroactive-application),
  [WilmerHale](https://www.wilmerhale.com/en/insights/blogs/wilmerhale-privacy-and-cybersecurity-law/20260514-seventh-circuit-weighs-in-on-critical-bipa-retroactivity-question)).
  No Illinois state appellate ruling on this was found.
- **ID verification is an active litigation target. Secondary:**
  - *Sosa v. Onfido* (N.D. Ill.): the court held selfie-to-ID "faceprints"
    plausibly are face-geometry scans and rejected a First Amendment defence;
    Onfido settled for **$28.5 million**
    ([National Law Review](https://natlawreview.com/article/selfie-id-biometric-verification-vendor-s-bid-dismissal-bipa-class-action-rejected),
    [settlement notice](https://docs.simpluris.com/websites/7b7dd14e-22b5-401d-9ad5-b760385a9e9b/documents/3123f7d9-f650-485c-9684-2353c41e07bf/Onfido_Sosa_LongFormNotice_1.pdf)).
  - *Davis v. Jumio* (N.D. Ill.): dismissal denied for ID + selfie verification
    done for a crypto exchange; the financial-institution exemption didn't
    save it at that stage ([Mondaq](https://www.mondaq.com/unitedstates/privacy-protection/1311022/selfie-id-biometric-verification-vendors-bid-for-dismissal-of-bipa-class-action-rejected)).
  - *Zellmer v. Meta*, 104 F.4th 1117 (9th Cir. 2024): face data is covered
    only if it can identify a person
    ([opinion](https://cdn.ca9.uscourts.gov/datastore/opinions/2024/06/17/22-16925.pdf)).
    Not binding in Illinois courts.
- **Native check:** computes nothing from faces, asks for no selfie, and
  reads only the barcode and the passport MRZ band
  (`TestPassportReaderUsesOnlyTheMRZBand`). Human review of a photo is the
  open question for counsel (`BIPA_ASSESSMENT.md`).
- **Biggest open risk:** the existing Persona / Stripe Identity flows, which
  the native check is built to **replace** (`VENDOR_REMOVAL.md`). Once
  `NATIVE_ID_CHECK_ONLY=true`, no new vendor checks start. What remains is
  past data: keep the redaction worker running and get Persona's written
  confirmation that selfies and any face templates are deleted.

### Driver's license information, 625 ILCS 5/6-117.1

- **Statute text** (ilga.gov, 29 Nov 2026; P.A. 104-821, eff. 7 Aug 2026):
  information from a license used for identification "may not be maintained
  or stored for longer than what is strictly necessary" and may not be
  "otherwise provided to any third party" (a); actual damages, at least $250
  per violation (b); includes mobile licenses (g).
- **Native check:** barcode fields are used in memory and **nothing from the
  barcode is stored** (`TestAssessKeepsNothingFromALicenseBarcode`); photos
  are deleted after review; nothing goes to third parties.
- **Open:** the 30-day limit for unreviewed photos; vendor transfers.

### Personal Information Protection Act, 815 ILCS 530

- **Statute text** (ilga.gov, 29 Nov 2026): § 5 "personal information"
  includes name plus "Driver's license number or State identification card
  number" and "Unique biometric data" (P.A. 99-503, eff. 1-1-17); § 10 breach
  notice to residents, and to the Attorney General if more than 500 Illinois
  residents (P.A. 100-201; 101-343); § 40 disposal must make data
  "unreadable, unusable, and undecipherable" (P.A. 97-483); § 45 reasonable
  security, and contracts that disclose the data must require it (P.A. 99-503).
- **Native check:** photos carry name and number until deleted, so they're
  PIPA data: private bucket, separate keys, deletion within seconds of the decision,
  `INCIDENT_RESPONSE.md` for § 10. **Open:** the bucket provider's contract
  terms (§ 45(b)).

## Other states

### California Civil Code § 1798.90.1 (license scanning)

- **Statute text** (california.public.law, 29 Nov 2026): a business "may scan
  or swipe" a DMV license or ID only (a)(1) "(A) To verify age or the
  authenticity of the driver's license or identification card", (B) to meet a
  legal recording requirement, (C) for check services, or "(D) To collect or
  disclose personal information that is required for reporting,
  investigating, or preventing fraud, abuse, or material misrepresentation."
  (a)(3): it "shall not retain or use any of the information obtained by that
  electronic means for any purpose other than as provided herein." (c):
  misdemeanor, up to one year or $10,000.
- "Swipe" and "scan" aren't defined; reading the PDF417 barcode should be
  assumed to be covered.
- **Native check:** reading the barcode to check the license is (A)/(D).
  **Changed in this PR:** the issuing state and expiry month read from the
  barcode are no longer stored; only yes/no results are kept.

### Texas Transportation Code § 521.126

- **Statute text** (texas.public.law, verified 26 May 2025): (b)(1) accessing
  or using electronically readable license information, and (b)(2) compiling
  or maintaining a database of it, are offences unless an exception applies;
  (c) Class A misdemeanor. (e)(1): (b)(1) "does not apply to a financial
  institution or a business that … accesses or uses electronically readable
  information for purposes of identification verification of an individual".
  (e)(1) doesn't lift (b)(2).
- **Native check:** reading for identity verification fits (e)(1). **Changed
  in this PR:** no barcode-derived data is kept per account, so nothing
  resembling a database under (b)(2).

### California CCPA/CPRA

- **Statute text:** § 1798.140(ae) makes driver's license, state ID and
  passport numbers "sensitive personal information" (cppa.ca.gov statute PDF).
- **Official:** the gross-revenue threshold is **$26,625,000**, effective 1 Jan
  2025 ([CPPA](https://cppa.ca.gov/regulations/cpi_adjustment.html)). The other
  thresholds (100,000 consumers or households; 50% of revenue from selling or
  sharing) weren't re-read.
- **Assessment:** BetterGuest likely isn't a covered "business" yet. If it
  becomes one: notice at collection, right to limit use of sensitive data, and
  the CPPA's risk-assessment rules.

### Colorado HB24-1130 (biometric identifiers)

- **Official bill page:** effective 1 July 2025; controllers of biometric
  identifiers need a public written policy, retention schedule, deletion
  dates, incident protocol, and notice and consent before collection.
  Whether it applies below the Colorado Privacy Act thresholds wasn't
  confirmed (the signed act PDF couldn't be read).
- **Native check:** not triggered (no biometric identifiers). Vendor selfie
  checks for Colorado residents: check.

### Washington My Health My Data Act, RCW 19.373

- **Statute text** (app.leg.wa.gov, 29 Nov 2026): "consumer health data"
  includes "(ix) Biometric data" (.010(8)(b)); "biometric data" includes face
  imagery "from which an identifier template can be extracted" (.010(4)).
  Small businesses are covered, with later compliance dates.
- **Native check:** not triggered. **Vendor selfie checks may be consumer
  health data** for anyone whose data is collected in Washington; the Act is
  enforced through the Washington Consumer Protection Act. Check before
  serving Washington users with a selfie flow.

### Texas Data Privacy and Security Act

- **Secondary** ([Texas AG](https://www.texasattorneygeneral.gov/consumer-protection/file-consumer-complaint/consumer-privacy-rights/texas-data-privacy-and-security-act),
  [DLA Piper](https://www.dlapiper.com/en-us/insights/publications/2023/05/texass-tough-new-consumer-privacy-law)):
  SBA-defined small businesses are generally exempt but may not **sell**
  sensitive data without consent.
- **Native check:** no data is sold. Not triggered.

## Federal

### FTC Act § 5 and the FTC Policy Statement on Biometric Information (18 May 2023)

- **Official:** [policy statement](https://www.ftc.gov/system/files/ftc_gov/pdf/p225402biometricpolicystatement.pdf).
  Unsubstantiated claims about a biometric or verification technology's
  accuracy or effectiveness can be deceptive; failing to assess foreseeable
  harms can be unfair. Whether it's been withdrawn since wasn't checked.
- **Native check:** no biometrics, and `VERIFICATION_ASSURANCE.md` limits
  claims to "ID reviewed". Never say "identity verified", "background
  checked" or "fraud-proof".

### ADA Title III / WCAG 2.2

- Not re-researched here. Courts have applied Title III to websites unevenly;
  WCAG 2.2 AA is the working target. The web pages provide an upload
  alternative and manual review; **a screen-reader audit is still needed.**

### GDPR

- Not assessed. Needed only if EU/UK residents verify.

## What changed because of this research

1. **No license-barcode data is stored** (California 1798.90.1(a)(3), Texas
   521.126(b)(2), Illinois 6-117.1(a)). Passports aren't DMV documents, so
   their issuing country and expiry month are still kept for reviewers.
2. Vendor selfie checks are flagged as the main legal exposure (BIPA, the
   Washington MHMDA, the Colorado biometric amendment).

## Still to verify

- Colorado HB24-1130's applicability below the CPA thresholds (signed act text).
- Other states with license-scanning laws (vendor guides list more; not checked).
- Current status of the FTC biometric policy statement.
- ADA case law in the Seventh Circuit for websites.
