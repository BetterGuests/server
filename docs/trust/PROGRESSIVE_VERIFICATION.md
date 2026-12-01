# Progressive guest verification

> **Status:** built, **off** (`GUEST_VERIFICATION` unset = every guest needs a
> current ID check, as before). **Not reviewed by a lawyer. Not legal advice.**
> Research behind it: `docs/trust/COMPLIANCE.md`.

## What it does

Every guest gives two light checks. The in-house ID check is asked for only
when a booking's risk calls for it. Every decision is made on the Go server;
the website only shows the steps.

| Level | Who | What |
| --- | --- | --- |
| Basics | Every guest, before their first booking | A verified mobile number (Clerk sends the code) and the current guest agreement |
| ID check | Only when a trigger fires | The in-house ID check (`internal/identity`): document photos, human review, photos deleted after the decision |
| Refused | A phone or card also on a banned account | Booking refused; at approval the guest counts as banned |

### Triggers (`internal/trust/policy.go`)

| Trigger | Limit | Why it's a risk signal |
| --- | --- | --- |
| Host requires ID | Host's per-listing switch | The host's choice |
| High total | $1,500 or more | More money at stake |
| Long stay | 14 nights or more | More exposure; longer stays can create tenancy questions |
| First stay, last minute | No completed stays, arriving today or tomorrow (listing's time zone) | The pattern most linked to parties and fraud on short-term rentals |
| Team flag | An admin sets it, with a reason | After a complaint or damage report |
| Shared phone or card | The same hash on another account | Possible duplicate or borrowed account |

Triggers use only facts about the booking, the listing and the account's own
history on BetterGuests, never age, location, name or any other personal
trait. `TestTriggersNeverUsePersonalTraits` fails if a new input is added, so
each one gets a fair-housing review. **To do before launch:** a short memo per
trigger with the incident data behind it, and monitoring of how often each
fires (see `COMPLIANCE.md`, fair housing).

## What is stored

| Data | Form | Kept until |
| --- | --- | --- |
| Mobile number | HMAC-SHA-256 keyed hash (`TRUST_HASH_KEY`, never in the database) | The number changes or is removed in Clerk, or the account is deleted |
| Card | Keyed hash of Stripe's card fingerprint | Account deletion |
| Guest agreement | Version and time accepted | Kept as the contract record |
| Team flag | Reason, who, when | Removed by an admin |
| Booking level | `basic` or `id_check` on the booking | With the booking |

Banned accounts' hashes are kept after deletion, because they are what stops
a banned guest from returning (fraud prevention; CCPA 1798.105(d)(2)).
No phone number, card number, face data or license data is stored.

## Turning it on

1. Merge server #33 and #34, then web #8 (its page copy describes this rule).
2. In Clerk, enable phone numbers as a user attribute (SMS codes).
3. Set on the API: `TRUST_HASH_KEY` (64+ hex characters, from a secure random
   source; never change it, or every hash stops matching) and
   `GUEST_VERIFICATION=progressive`.
4. Make sure someone reviews triggered ID checks within 7 days.
5. Replace the placeholder Privacy and Terms pages (see `COMPLIANCE.md`).

To turn it off, unset `GUEST_VERIFICATION`. Bookings already made keep
their level; new ones need an ID check again.

## Not built yet

- A host screen for the per-listing switch and an admin screen for the team
  flag (the API exists: `PUT /api/v1/listings/{id}/guest-id-requirement`,
  `PUT /api/v1/admin/accounts/{id}/id-requirement`).
- An appeal flow for `booking_refused` beyond "contact support" (needed if
  California's automated-decision rules or Colorado's SB26-189 apply).
- A damage-claim flow that follows the card-network rules (the guest
  agreement promises an itemized notice and the guest's approval of the
  exact amount before any card charge).
- Apple and Google Wallet IDs as a faster ID check (needs Apple and Google
  onboarding).

## Tuning

The limits in `DefaultThresholds` are starting points. Review them after
the first months of bookings: how often each trigger fires, how many
triggered guests drop off, and which incidents the triggers missed.
