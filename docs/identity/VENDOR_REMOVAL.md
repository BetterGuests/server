# Removal of Persona and Stripe Identity

Both vendors were removed from the code on 29 November 2026. The native check
(`/verify/id`) is the only way to verify. Other documents in this folder that
describe vendor checks are analysis written before the removal.

## What the server no longer does

- Start, resume or read vendor checks, or accept their webhooks.
- Ask a vendor to delete a check, on request, on account deletion or after the
  retention period. `redacted_at` now means this database's copy was erased.
- Show the vendor review queue. Vendor checks still waiting there stay undecided;
  those people can verify with the native check.

## Steps outside the code

1. Ask Persona in writing to delete all BetterGuest inquiry data, including
   selfies and any face templates, and keep the confirmation. The inquiry ids are
   `persona_inquiry_id` values starting `inq_` in `app.identity_verifications`.
2. Do the same in the Stripe dashboard for any `vs_` sessions.
3. Turn off the Persona and Stripe Identity webhooks and revoke their keys.
4. Remove `PERSONA_*`, `IDENTITY_PROVIDER`, `STRIPE_IDENTITY_*`,
   `ID_FINGERPRINT_KEY` and `NATIVE_ID_CHECK_ONLY` from the API service, and
   `PERSONA_ENVIRONMENT_ID` and `NATIVE_ID_CHECK` from the website.
