# Channex

> **Not ready for real hosts.** Leave `CHANNEX_API_KEY` unset in production until every item in
> [Before real hosts use it](#before-real-hosts-use-it) is done. Approved bookings are not sent to
> the host's property system yet, so a connected listing can be double booked.

Channex passes prices and open dates from a host's property system to booking sites. Better Guests
is one of those booking sites, through the Channex
[Open Channel API](https://docs.channex.io/for-ota/open-channel-api). Hosts do not connect Airbnb
or Vrbo through this.

| Part | State |
| --- | --- |
| Host connects a listing, sees its status, disconnects | Built |
| Prices, minimum stays, closed dates and stay rules come in | Built |
| Approved and cancelled bookings go out | **Not built** |
| Availability check with Channex before approval | **Not built** |
| Asking Channex to resend everything | **Not built** |
| Tested against Channex's staging site | **Not done** |

## Before real hosts use it

Ask Channex (support@channex.io) first. The answers decide how the rest is built.

- [ ] Can we send a booking without card details? Their docs mark `guarantee` as required, and we
      never collect a card for the stay.
- [ ] Is `date_to` the last night changed, or the day after? We assume the last night. If that is
      wrong, every synced range is one night too long.
- [ ] What status and body do they expect when we refuse a change? We send `422` after applying the
      usable part. Do they retry?
- [ ] Is the minimum stay field `min_stay` or `min_stay_arrival`? The docs say both. We read either.
- [ ] Can updates arrive late, twice or out of order? We apply them in the order they arrive.
- [ ] Is $300 a year the full cost, and which US vacation rental systems could connect to us?

Then build and check:

- [ ] Send approved and cancelled bookings through a saved queue with retries.
- [ ] Check the dates with Channex at approval.
- [ ] Request a full resend after a failure or a long silence, and alert the host.
- [ ] Update the privacy policy before any guest details go to Channex.
- [ ] Warn hosts that syncing replaces nightly prices they set themselves.
- [ ] Show guests the no-arrival, no-departure and maximum stay rules in the calendar. Today those
      requests are refused with the general "dates not available" message.
- [ ] Test on Channex staging, pass certification, and pilot with one host.
- [ ] Remove the "Bookings you approve here are not sent" note in the web app
      (`src/lib/components/ChannexSync.svelte`), but only once bookings really are sent.

## Turn it on

| Variable | Meaning |
| --- | --- |
| `CHANNEX_API_KEY` | Secret that Channex sends in the `api-key` header. At least 32 characters. Unset means off. |

While it is unset, no Channex route exists and the web app hides the section. Run migration
`00123_channex_links.sql` first.

To turn it off, have connected hosts disconnect first, then unset the key. Dates already closed stay
closed, and prices by date stay locked on listings that are still connected, while the Disconnect
button is hidden.

In the Channex Open Channel settings, use `https://<API_PUBLIC_URL>/api/v1/channex` as the endpoint.

## How a host connects

1. In Settings, PMS integrations, the host picks Connect next to a listing and copies its code.
2. They paste the code into their property system as the hotel code and match their unit.
3. The listing shows "Waiting" until the first update arrives, then when it was last updated.

## Routes

Called by Channex, with the `api-key` header:

| Route | Does |
| --- | --- |
| `GET /api/v1/channex/test_connection/?hotel_code=` | Confirms the code |
| `GET /api/v1/channex/mapping_details/?hotel_code=` | Describes the listing as one room with one USD rate |
| `POST /api/v1/channex/changes/` | Applies prices, dates and rules |

Called by the signed-in host:

| Route | Does |
| --- | --- |
| `GET /api/v1/hosting/channex` | Lists the host's connections |
| `POST /api/v1/listings/{listing_id}/channex` | Connects, or replaces the code |
| `DELETE /api/v1/listings/{listing_id}/channex` | Disconnects. Synced dates stay closed |
| `DELETE /api/v1/listings/{listing_id}/channex/dates` | After disconnecting, opens the synced dates and removes synced prices |

## Design decisions

- **The code is a secret, not the listing id.** The listing id is public, so using it would let
  anyone attach their property system to another host's listing. The code is random, belongs to one
  listing, and can be replaced. It is stored readable, like calendar links, because it has to go
  back to Channex with each booking. The web app never saves it on the device.
- **Closed dates use the existing calendar tables.** They are stored as blocks on a calendar feed
  with `source = 'channex'`, so search, availability, booking and approval already respect them.
  The 15-minute calendar download skips these feeds.
- **Sold out and stop-sell are kept apart.** Clearing one does not reopen a night the other closes.
- **When unsure, stay closed.** Once a system has sent availability, nights it never mentioned are
  closed. Disconnecting does not reopen anything.
- **A bad price does not block a closed date.** The usable part of an update is applied, and the
  host sees what was wrong.
- **Stay rules are enforced by a database trigger** on new booking requests.
- **Updates to one listing take turns** using a row lock.

## Tests

`src/third_party_integrations/channex/tests.rs` covers reading updates, code ownership and
replacement, synced dates and prices reaching bookings, and disconnecting. The database tests are
skipped unless the test database settings are present.
