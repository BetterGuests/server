# Written information security program (WISP)

> **Draft by an engineer. Not reviewed by a lawyer. Not legal advice.**
> November 30, 2026. Massachusetts 201 CMR 17.00 requires a written program
> from anyone holding a Massachusetts resident's personal information (a
> name with a license or passport number counts, and ID photos show both).
> New York's SHIELD Act (GBL 899-bb) requires reasonable safeguards, and
> BIPA 15(e) requires care at least equal to other confidential data.
> Jason (owner) must adopt, date and sign this, and review it yearly.

## 1. Owner and scope

- **Program owner:** Jason Coawette (to confirm), responsible for this program.
- **Covers:** ID photos and selfies (identity bucket), verification results,
  phone and card hashes, account data, payment references, and every system
  that touches them (Railway services, Postgres, buckets, Clerk, Stripe).

## 2. Risk assessment

Reviewed yearly and on any major change. Current main risks: a leaked
storage or database credential; an over-broad admin account; ID images in
logs, analytics or error reports; a deletion job that silently fails.

## 3. Safeguards in place

| Area | Safeguard |
| --- | --- |
| Minimization | Nothing from license barcodes stored; photos deleted after the decision (at most 7 days unreviewed); face measurements never stored |
| Access | Row-level security on every table; reviewers are admins, can't review their own check, every photo view is audited |
| Separation | The identity service has no public address; only the API reaches it, with signed requests; ID photos live in their own private bucket |
| Encryption | TLS in transit; provider encryption at rest (Railway Postgres and buckets) |
| Secrets | In Railway variables only, never in code or logs; `TRUST_HASH_KEY` and `IDENTITY_SERVICE_SECRET` rotated if exposed |
| Logging | Errors are logged by type, never with document content; ID pages excluded from analytics; no ID images in Sentry or session replay |
| Deletion | A worker deletes photos and marks them deleted only after the bucket confirms; failures alert |
| Vendors | Clerk (sign-in, SMS), Stripe (payments, card data), Railway (hosting); none receives ID images |

## 4. People

- Only named team members get admin access; access is removed the day
  someone leaves.
- Reviewers read this program and the ID-check guide before reviewing.

## 5. Incidents

Follow `docs/identity/INCIDENT_RESPONSE.md`: contain, assess which states'
residents are affected, notify within the shortest deadline that applies
(as short as 30 days in some states), and record the review.

## 6. Review

- [ ] Adopted by the owner (date and signature)
- [ ] Reviewed yearly, and after any incident or major change
