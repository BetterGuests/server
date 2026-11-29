# Regulatory matrix: native ID check

**Not legal advice. Nothing here is a finding of compliance.** Technical
controls support legal obligations; they don't satisfy them on their own.

**Sources.** "Retrieved" rows were read from the official text on ilga.gov on
29 November 2026, with the source line shown. Rows marked **"not retrieved"**
are listed from general knowledge as items to research; their sections,
wording and effective dates must be verified against the official source
before anyone relies on them.

Legal review status for every row: **pending**.

## Illinois

| Law | Section | Source | Effective (per source) | Applies? | Technical controls | Where | Tests | Open risk |
|---|---|---|---|---|---|---|---|---|
| Biometric Information Privacy Act, 740 ILCS 14 | §§ 10, 15, 20 | ilga.gov (retrieved) | §§ 10, 20: P.A. 103-769, eff. 8-2-24; § 15: P.A. 95-994, eff. 10-3-08 | **Designed not to apply** to the native check: no face geometry is computed. Likely applies to vendor checks with selfie/liveness | No face detection, matching or liveness; MRZ band and barcode only; no selfie | `internal/identity/{intake,reader}.go` | `TestPassportReaderUsesOnlyTheMRZBand` | Human review of ID photos; vendor flows. See `BIPA_ASSESSMENT.md` |
| Driver's license information, 625 ILCS 5/6-117.1 | (a)–(g) | ilga.gov (retrieved) | P.A. 104-821, eff. 8-7-26 | **Yes** when a license is presented | Fields read in memory only and not stored; photos deleted after decision; no third parties | `assess.go`, `worker.go`, `DATA_RETENTION.md` | "the worker deletes finished photos" | "strictly necessary" period for unreviewed photos; vendor transfers under (a)/(c)/(e) |
| Personal Information Protection Act, 815 ILCS 530 | § 5 (definitions) | ilga.gov (retrieved) | P.A. 99-503, eff. 1-1-17 | **Yes**: "personal information" includes name + "Driver's license number or State identification card number" and "Unique biometric data" | Numbers aren't stored; photos encrypted at rest in a private bucket and deleted | `DATA_RETENTION.md` | — | Photos themselves show name + number until deleted |
| PIPA | § 10 (breach notice; Attorney General notice when > 500 Illinois residents) | ilga.gov (retrieved) | P.A. 100-201, eff. 8-18-17; 101-343, eff. 1-1-20 | Yes | Audit trail, minimal storage | `INCIDENT_RESPONSE.md` | — | Notice process is operational, not code |
| PIPA | § 40 (disposal "unreadable, unusable, and undecipherable") | ilga.gov (retrieved) | P.A. 97-483, eff. 1-1-12 | Yes | Object deletion; no bucket versions | `worker.go`, `RAILWAY_DEPLOYMENT.md` | worker tests | Backup ageing |
| PIPA | § 45 (reasonable security; contracts must require it) | ilga.gov (retrieved) | P.A. 99-503, eff. 1-1-17 | Yes | RLS, signed internal calls, isolated service, encryption at rest | `THREAT_MODEL.md` | security tests | Bucket vendor contract terms |

## United States (federal), **not retrieved**

| Law | Likely relevance | Controls | Status |
|---|---|---|---|
| FTC Act § 5 (unfair or deceptive practices) | Claims about what verification proves; data security | `VERIFICATION_ASSURANCE.md` copy rules | Research needed |
| FTC guidance "Protecting Personal Information: A Guide for Business" | Security practices benchmark | `THREAT_MODEL.md` | Research needed |
| Americans with Disabilities Act, Title III | Accessible alternatives to camera capture | Upload alternative, manual review, no auto-rejection on quality | Web UI must meet WCAG 2.2 AA |

## Other jurisdictions, **not retrieved**

| Law | Likely relevance | Status |
|---|---|---|
| California CCPA/CPRA (Civil Code 1798.100 et seq.; CPPA regulations) | Government ID numbers as sensitive personal information; notice at collection; right to delete and limit | Research needed if California residents are served |
| Texas Capture or Use of Biometric Identifier Act (Bus. & Com. Code § 503.001) | Biometrics, if ever added | Research before any biometric feature |
| Washington biometric identifiers law (RCW 19.375); Washington My Health My Data Act | Biometrics | Research before any biometric feature |
| Other state privacy laws with sensitive-data rules (e.g. Colorado, Connecticut, Virginia) | ID numbers / biometrics as sensitive data | Research needed |
| EU/UK GDPR (Reg. 2016/679), Arts. 5, 6, 9, 25, 32, 35 | If EU/UK guests verify: lawful basis, minimisation, security, DPIA; Art. 9 if biometrics | Research needed; `PRIVACY_IMPACT_ASSESSMENT.md` is structured to extend into a DPIA |
| WCAG 2.2 (W3C Recommendation) | Engineering accessibility target | Applies to the web UI |
