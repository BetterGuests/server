# Native ID check documentation

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Read this first.** These documents were written by BetterGuest engineering.
> **None of them has been reviewed by a lawyer, and none of them is legal
> advice.** Nothing in this folder states that BetterGuest complies with any
> law. The feature they describe is **not merged, not deployed, and switched
> off** (server PRs #17–#30, web PR #7). Each document starts with a status
> block saying what has and hasn't been verified.

## Status at a glance

| Document | Kind | Legal review | Verified | Biggest open item |
|---|---|---|---|---|
| [ARCHITECTURE](ARCHITECTURE.md) | Engineering design | none | matches code | never run on Railway |
| [API_REFERENCE](API_REFERENCE.md) | Engineering reference | none | routes tested | not checked against a deployment |
| [VERIFICATION_ASSURANCE](VERIFICATION_ASSURANCE.md) | Product policy | none | enforced and tested | "ID reviewed" wording needs counsel |
| [THREAT_MODEL](THREAT_MODEL.md) | Security analysis | none | controls tested locally | no independent security test |
| [TESTING](TESTING.md) | Test plan and results | n/a | local runs, CI with the real Railway readers, axe audit | real phones, screen readers, staging |
| [RAILWAY_DEPLOYMENT](RAILWAY_DEPLOYMENT.md) | Ops runbook (draft) | none | settings match code | **never executed** |
| [INCIDENT_RESPONSE](INCIDENT_RESPONSE.md) | Ops runbook (draft) | none | switches exist | **never drilled** |
| [DATA_RETENTION](DATA_RETENTION.md) | Retention policy (draft) | none | deletion tested | periods not approved |
| [PRIVACY_IMPACT_ASSESSMENT](PRIVACY_IMPACT_ASSESSMENT.md) | Privacy assessment (draft) | none | describes built system | **not signed off** |
| [REGULATORY_MATRIX](REGULATORY_MATRIX.md) | Legal research by an engineer | none | statute quotes as dated | applicability is for counsel |
| [BIPA_ASSESSMENT](BIPA_ASSESSMENT.md) | Legal research by an engineer | none | statute text as dated | human photo review question |
| [VENDOR_REMOVAL](VENDOR_REMOVAL.md) | Record and follow-up steps | none | code removed | vendor deletion not requested |
| [LEGAL_REVIEW_CHECKLIST](LEGAL_REVIEW_CHECKLIST.md) | Release gates | **gates open** | engineering gates | all legal gates |

## Labels used in these documents

| Label | Meaning |
|---|---|
| **statute text** | Read from the official legislature site, or a verbatim mirror, on the date shown |
| **secondary** | Only law-firm, news or vendor summaries were read; verify before relying on it |
| **not retrieved** | Listed from general knowledge as something to research; not checked at all |
| **default** | An engineering setting chosen to keep data short; not an approved legal period |
| **draft** | Not approved by anyone outside engineering |
| **pending counsel** | A question only a lawyer can answer; listed in LEGAL_REVIEW_CHECKLIST |
