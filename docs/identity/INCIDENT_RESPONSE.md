# Incident response: native ID check

> **Selfie comparison: off in every state, Arizona included** (decision of 30 Nov
> 2026). The code ignores `IDENTITY_FACE_MATCH=true` (`selfieCheckAllowed = false`
> in `cmd/identity/main.go`), so everyone gets the ID-only check. Passages about the
> selfie describe what would apply if it were ever turned on, which takes a code
> change and a lawyer's sign-off. See `FACE_MATCH_REGIONS.md`.

> **Document status**
>
> | | |
> |---|---|
> | Type | Operations runbook (draft) |
> | Legal review | **Not reviewed by a lawyer. Not legal advice.** Nothing here states that BetterGuest complies with any law. Breach-notice duties are for counsel to confirm. |
> | Code | Describes server PRs #17–#30 and web PR #7. **Not merged, not deployed; the feature is off** (`IDENTITY_SERVICE_URL` unset, `NATIVE_ID_CHECK` off). |
> | Verified | The containment switches (env vars, scale to 0, legal hold) exist in code. |
> | Not verified | **Never exercised**: no drill has been run. |
> | Last updated | 29 November 2026 |

For incidents that could expose ID photos or verification decisions. Use with
the company's general incident process. **Legal notice duties need counsel.**

## Triggers

- Alert: photos not deleted (`"ID documents could not be deleted"`).
- Alert: unsigned calls to the service (`"Refused an unsigned identity request"` spike).
- `IDENTITY_SERVICE_SECRET` or bucket keys exposed (commit, log, screenshot, chat).
- A reviewer account compromised, or unexpected `document_viewed` audit events.
- A verification approved that shouldn't have been.
- Bucket made public or accessed from an unknown location.

With selfie comparison on, selfies and face scores are in scope too, and
biometric data may carry its own notice duties. To stop new comparisons, unset
`IDENTITY_FACE_MATCH`.

## First hour

1. **Contain.** Remove `IDENTITY_SERVICE_URL` and `IDENTITY_SERVICE_SECRET`
   from the API and redeploy (routes return 404), or scale the service to 0
   (API returns 503). Nothing is approved while it's off.
2. **Rotate.** New `IDENTITY_SERVICE_SECRET` on both services; new bucket
   access key; revoke the old one. Remove the admin row of any compromised
   reviewer (`app.admin_accounts`).
3. **Preserve.** Export `app.identity_audit_events` for the period, the bucket
   access logs, and Railway logs. Don't delete photos that are evidence until
   counsel decides: place a legal hold on the affected sessions
   (`POST /api/v1/admin/identity/reviews/{id}/hold`) so the worker keeps them.
4. **Record** times, people involved and actions in the incident log.

## Assess

- Which sessions and photos could have been read? Bucket logs and
  `document_viewed` events, by session.
- Were any decisions changed? `decided_*` events and `identity_verifications`
  rows with `native_` prefix in the window.
- Whose data? Accounts on affected sessions (`identity_sessions.account_id`).

## Notify (counsel decides)

Illinois PIPA (815 ILCS 530) § 10 requires notice to Illinois residents "in
the most expedient time possible and without unreasonable delay" after a breach
of "personal information", which includes a name with a driver's license or
state ID number. Photos of IDs carry both. If more than 500 Illinois residents
are affected by a single breach, the Attorney General must also be notified
(§ 10, retrieved 29 Nov 2026). Other states' and countries' rules may apply
(`REGULATORY_MATRIX.md`).

## Recover

1. Fix the cause; add a test for it.
2. Revoke wrongly approved checks (`revoke`, reason `revoked_by_team` or
   `suspected_tampering`), and ask those people to verify again.
3. Re-enable: set the variables again, run the staging smoke test
   (`RAILWAY_DEPLOYMENT.md` § 7), then production.
4. Resume the worker; confirm the backlog of photos is deleted.
5. Write the post-incident review within 5 working days.
